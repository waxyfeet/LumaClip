//! What belongs to one replay.
//!
//! The recorder stores its footage in pieces of a few seconds. A replay is made of the
//! newest of them, as far back as the length that was asked for reaches. Only what was
//! recorded counts towards that length: a pause, a private window in front or a piece that
//! was lost leaves a gap, and what came before the gap still belongs to the replay.

use crate::ring::{crc32_ieee, GopChunk};
use lumaclip_core::{ColorSpaceEpoch, VideoCodec};
use std::ops::Range;

/// A break in the recording longer than this (Pause, a private window, an outage) is cut
/// out of a clip. In a shorter one the last picture stands still, and the sound goes on.
pub(crate) const CUT_GAP_US: i64 = 2_000_000;
/// After a break longer than this a replay does not go further back: what came before it
/// was another occasion.
const LONGEST_GAP_US: i64 = 300_000_000;

/// What the pieces of one video file have in common: picture size, frame rate, codec, HDR
/// or not, and the encoder's stream header. A file describes each of them once, for all of
/// its pictures.
///
/// How bright Windows shows white and what the display says about itself are not part of it.
/// They change when the user moves the brightness slider, and the stream stays the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StreamFormat {
    width: u32,
    height: u32,
    fps: u32,
    codec: VideoCodec,
    is_hdr: bool,
    /// Checksum of the stream header. `None`: the piece came without one and continues the
    /// stream it is in.
    header: Option<u32>,
}

impl StreamFormat {
    pub fn of(gop: &GopChunk) -> Self {
        Self {
            width: gop.width,
            height: gop.height,
            fps: gop.fps,
            codec: gop.codec,
            is_hdr: gop.color_epoch.is_hdr(),
            header: (!gop.sequence_header.is_empty()).then(|| crc32_ieee(&gop.sequence_header)),
        }
    }

    /// Whether a piece of the format `other` can be in the same file. When it can, a stream
    /// header that was not known until now is the one to compare with from here on.
    pub fn take_in(&mut self, other: &Self) -> bool {
        let header = other.header.or(self.header);
        let same = Self { header, ..*self } == Self { header, ..*other };
        if !same || (self.header.is_some() && self.header != header) {
            return false;
        }
        self.header = header;
        true
    }
}

pub(crate) fn sdr_white_nits(epoch: &ColorSpaceEpoch) -> Option<f32> {
    match epoch {
        ColorSpaceEpoch::HdrRec2020Pq {
            sdr_white_level_nits,
            ..
        } => Some(*sdr_white_level_nits),
        ColorSpaceEpoch::SdrRec709 => None,
    }
}

/// What there is to know about a piece without looking at its pictures.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PieceInfo {
    pub gop_id: u64,
    /// When its first picture was taken.
    pub from_us: i64,
    /// When its last picture ends. Not the end the piece was closed with: when the pictures
    /// had stopped coming, that can be minutes later.
    pub until_us: i64,
    pub format: StreamFormat,
    pub sdr_white_nits: Option<f32>,
}

impl PieceInfo {
    pub fn of(gop: &GopChunk) -> Self {
        let from_us = gop.video_packets.first().map_or(gop.start_pts_us, |p| p.pts_us);
        Self {
            gop_id: gop.gop_id,
            from_us,
            until_us: gop
                .video_packets
                .last()
                .map_or(from_us, |p| (p.pts_us + p.duration_us).max(from_us)),
            format: StreamFormat::of(gop),
            sdr_white_nits: sdr_white_nits(&gop.color_epoch),
        }
    }

    pub fn footage_us(&self) -> i64 {
        self.until_us - self.from_us
    }
}

/// How much footage was recorded at each brightness of Windows' white.
#[derive(Debug, Default)]
pub(crate) struct WhiteLevels(Vec<(f32, i64)>);

impl WhiteLevels {
    pub fn add(&mut self, piece: &PieceInfo) {
        let Some(nits) = piece.sdr_white_nits else {
            return;
        };
        match self.0.iter_mut().find(|(level, _)| *level == nits) {
            Some((_, footage_us)) => *footage_us += piece.footage_us(),
            None => self.0.push((nits, piece.footage_us())),
        }
    }

    /// The one that covers most of the footage.
    pub fn longest(&self) -> Option<f32> {
        self.0.iter().max_by_key(|(_, us)| *us).map(|(nits, _)| *nits)
    }
}

/// A break in the recording that a clip jumps over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipGap {
    /// Where in the clip the jump is.
    pub at_ms: u64,
    /// For how long nothing was recorded there.
    pub length_ms: u64,
}

/// Why a replay does not go further back although there is older footage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftOutWhy {
    /// It has another picture size, frame rate, codec, HDR state or stream header, and one
    /// file can only have one of each.
    OtherFormat,
    /// Nothing was recorded for more than five minutes in between.
    LongGap,
}

/// Older footage that a replay of the length asked for would have reached, and that is in
/// none of its clips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeftOut {
    pub footage_ms: u64,
    pub why: LeftOutWhy,
}

/// What the user should know about a replay. Plain figures: the words are made elsewhere.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplayNotes {
    /// How much footage it has. As a rule a little more than was asked for, because it
    /// starts at the beginning of a piece.
    pub footage_ms: u64,
    /// The breaks in the recording that are cut out of it, oldest first.
    pub gaps: Vec<ClipGap>,
    pub left_out: Option<LeftOut>,
    /// What was recorded after its end and could not be stored: when this is not 0, the
    /// replay does not reach up to now.
    pub lost_at_end_ms: u64,
    /// How bright Windows showed white for most of it (HDR only).
    pub sdr_white_nits: Option<f32>,
    /// When it ends, on the clock of the time stamps.
    pub end_pts_us: i64,
}

/// Footage from before the picture changed is a clip of its own when there is, and when it
/// takes, this much of it. Less is only a window that had another size for a moment.
const WORTH_A_CLIP_US: i64 = 2_000_000;

/// The clips that a replay of `asked_us` is saved as, the newest first: which pieces each of
/// them has, and what there is to say about it. As a rule it is one. What was recorded before
/// that in another format, within the length asked for, cannot be in the same file, and gets
/// one of its own.
pub(crate) fn clips_of_a_replay(
    pieces: &[PieceInfo],
    asked_us: i64,
) -> Vec<(Range<usize>, ReplayNotes)> {
    let mut clips = Vec::new();
    let (mut end, mut missing_us) = (pieces.len(), asked_us);
    while end > 0 && (clips.is_empty() || missing_us >= WORTH_A_CLIP_US) {
        let (count, notes) = newest_footage(pieces[..end].iter(), missing_us);
        let begin = end - count;
        let has_older = notes.left_out.is_some_and(|rest| rest.why == LeftOutWhy::OtherFormat);
        let footage_us = notes.footage_ms as i64 * 1000;
        missing_us -= footage_us;
        if clips.is_empty() || footage_us >= WORTH_A_CLIP_US {
            clips.push((begin..end, notes));
        }
        if !has_older {
            break;
        }
        end = begin;
    }
    clips
}

/// Goes back from the newest piece until there are `asked_us` of footage, or until one file
/// cannot go on. `pieces` are in the order they were recorded in. Returns how many of the
/// newest belong to the replay, and what there is to say about them.
fn newest_footage<'a>(
    pieces: impl DoubleEndedIterator<Item = &'a PieceInfo>,
    asked_us: i64,
) -> (usize, ReplayNotes) {
    let mut older = pieces.rev();
    let Some(newest) = older.next() else {
        return (0, ReplayNotes::default());
    };
    let mut count = 1;
    let mut format = newest.format;
    let mut white = WhiteLevels::default();
    white.add(newest);
    let mut begins_us = newest.from_us;
    let mut footage_us = newest.footage_us();
    // The length of the clip so far, with the gaps in which the picture stands still, and
    // how much of it comes after each gap that is cut out.
    let mut clip_us = footage_us;
    let mut cuts = Vec::new();
    let mut left_out = None;

    while footage_us < asked_us {
        let Some(piece) = older.next() else { break };
        let gap_us = begins_us - piece.until_us;
        let ends_here = if gap_us > LONGEST_GAP_US {
            Some(LeftOutWhy::LongGap)
        } else if !format.take_in(&piece.format) {
            Some(LeftOutWhy::OtherFormat)
        } else {
            None
        };
        if let Some(why) = ends_here {
            let older_us = piece.footage_us() + older.map(PieceInfo::footage_us).sum::<i64>();
            left_out = Some(LeftOut {
                footage_ms: whole_ms(older_us.min(asked_us - footage_us)),
                why,
            });
            break;
        }
        if gap_us > CUT_GAP_US {
            cuts.push((clip_us, gap_us));
        } else {
            clip_us += gap_us.max(0);
        }
        count += 1;
        white.add(piece);
        begins_us = piece.from_us;
        footage_us += piece.footage_us();
        clip_us += piece.footage_us();
    }

    let gaps = cuts
        .iter()
        .rev()
        .map(|(after_us, gap_us)| ClipGap {
            at_ms: whole_ms(clip_us - after_us),
            length_ms: whole_ms(*gap_us),
        })
        .collect();
    let notes = ReplayNotes {
        footage_ms: whole_ms(footage_us),
        gaps,
        left_out,
        lost_at_end_ms: 0,
        sdr_white_nits: white.longest(),
        end_pts_us: newest.until_us,
    };
    (count, notes)
}

pub(crate) fn whole_ms(us: i64) -> u64 {
    (us.max(0) / 1000) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: i64 = 1_000_000;

    const FORMAT: StreamFormat = StreamFormat {
        width: 2560,
        height: 1440,
        fps: 60,
        codec: VideoCodec::Av110Bit,
        is_hdr: true,
        header: Some(1),
    };

    fn piece(from_us: i64, length_us: i64) -> PieceInfo {
        PieceInfo {
            gop_id: 0,
            from_us,
            until_us: from_us + length_us,
            format: FORMAT,
            sdr_white_nits: Some(200.0),
        }
    }

    /// Pieces of 3 seconds, one after another, with the given gaps between them.
    fn with_gaps(gaps_us: &[i64]) -> Vec<PieceInfo> {
        let mut pieces = vec![piece(0, 3 * SEC)];
        for gap in gaps_us {
            let from = pieces.last().unwrap().until_us + gap;
            pieces.push(piece(from, 3 * SEC));
        }
        pieces
    }

    #[test]
    fn a_pause_keeps_what_came_before_it() {
        // From a dropped frame to a pause of five minutes: nothing ends the replay.
        for gap_us in [0, 1, 16_667, 400_000, 500_001, 1_500_000, 2 * SEC, 2 * SEC + 1, 60 * SEC, 300 * SEC] {
            let pieces = with_gaps(&[0, gap_us, 0]);
            let (count, notes) = newest_footage(pieces.iter(), 60 * SEC);
            assert_eq!(count, 4, "gap of {gap_us} us");
            assert_eq!(notes.footage_ms, 12_000, "only what was recorded counts");
            assert_eq!(notes.left_out, None);
            // The user is told about the ones that are cut out.
            let expected = if gap_us > 2 * SEC {
                vec![ClipGap { at_ms: 6_000, length_ms: whole_ms(gap_us) }]
            } else {
                Vec::new()
            };
            assert_eq!(notes.gaps, expected, "gap of {gap_us} us");
        }
    }

    #[test]
    fn a_break_of_more_than_five_minutes_ends_the_replay() {
        let pieces = with_gaps(&[0, 0, 300 * SEC + 1, 0]);
        let (count, notes) = newest_footage(pieces.iter(), 60 * SEC);
        assert_eq!(count, 2);
        assert_eq!(notes.footage_ms, 6_000);
        assert_eq!(
            notes.left_out,
            Some(LeftOut { footage_ms: 9_000, why: LeftOutWhy::LongGap })
        );
        // Nothing is left out when the length asked for is reached without it.
        assert_eq!(newest_footage(pieces.iter(), 6 * SEC).1.left_out, None);
        // And no more than what was asked for.
        assert_eq!(
            newest_footage(pieces.iter(), 8 * SEC).1.left_out,
            Some(LeftOut { footage_ms: 2_000, why: LeftOutWhy::LongGap })
        );
    }

    #[test]
    fn the_length_asked_for_is_counted_in_footage() {
        // Two minutes of footage with a pause of a minute after every 30 seconds.
        let mut gaps = vec![0; 39];
        for pause in [9, 19, 29] {
            gaps[pause] = 60 * SEC;
        }
        let pieces = with_gaps(&gaps);
        let (count, notes) = newest_footage(pieces.iter(), 120 * SEC);
        assert_eq!((count, notes.footage_ms), (40, 120_000));
        let at: Vec<u64> = notes.gaps.iter().map(|g| g.at_ms).collect();
        assert_eq!(at, [30_000, 60_000, 90_000]);

        // Whole pieces: the one that reaches the length is in it completely, the next is not.
        let (count, notes) = newest_footage(pieces.iter(), 31 * SEC);
        assert_eq!((count, notes.footage_ms), (11, 33_000));
        assert_eq!(notes.gaps, [ClipGap { at_ms: 3_000, length_ms: 60_000 }]);
        assert_eq!(newest_footage(pieces.iter(), 1).0, 1);
        assert_eq!(newest_footage(pieces.iter(), 0).0, 1);
        assert_eq!(newest_footage([].iter(), 120 * SEC), (0, ReplayNotes::default()));
    }

    #[test]
    fn a_picture_that_stands_still_moves_the_later_gaps() {
        let pieces = with_gaps(&[1_500_000, 10 * SEC]);
        let (_, notes) = newest_footage(pieces.iter(), 60 * SEC);
        assert_eq!(notes.gaps, [ClipGap { at_ms: 7_500, length_ms: 10_000 }]);
        assert_eq!(notes.footage_ms, 9_000, "a still picture is not footage");
        assert_eq!(notes.end_pts_us, pieces[2].until_us);
    }

    #[test]
    fn a_replay_starts_where_the_format_changed() {
        let others = [
            StreamFormat { width: 1920, ..FORMAT },
            StreamFormat { height: 1080, ..FORMAT },
            StreamFormat { fps: 120, ..FORMAT },
            StreamFormat { codec: VideoCodec::Hevc10Bit, ..FORMAT },
            StreamFormat { is_hdr: false, ..FORMAT },
            StreamFormat { header: Some(2), ..FORMAT },
        ];
        for other in others {
            let mut pieces = with_gaps(&[0; 7]);
            // Back to the first format after two pieces: they are in between all the same.
            pieces[3].format = other;
            pieces[4].format = other;
            let (count, notes) = newest_footage(pieces.iter(), 120 * SEC);
            assert_eq!(count, 3, "{other:?}");
            assert_eq!(
                notes.left_out,
                Some(LeftOut { footage_ms: 15_000, why: LeftOutWhy::OtherFormat }),
                "{other:?}"
            );
        }
    }

    /// For each clip: how many pieces it has, and what else of them is in none.
    fn clips(pieces: &[PieceInfo], asked_secs: i64) -> Vec<(usize, Option<LeftOutWhy>)> {
        let clips = clips_of_a_replay(pieces, asked_secs * SEC);
        let mut end = pieces.len();
        for (range, _) in &clips {
            assert!(range.end <= end, "{clips:?}");
            end = range.start;
        }
        clips.iter().map(|(range, notes)| (range.len(), notes.left_out.map(|rest| rest.why))).collect()
    }

    /// The game has gone from full screen to a window: what came before is not lost.
    #[test]
    fn what_was_recorded_before_the_picture_changed_is_a_clip_of_its_own() {
        const OTHER: Option<LeftOutWhy> = Some(LeftOutWhy::OtherFormat);
        let small = StreamFormat { width: 1280, height: 720, ..FORMAT };
        let mut pieces = with_gaps(&[0; 9]);
        for piece in &mut pieces[8..] {
            piece.format = small;
        }
        assert_eq!(clips(&pieces, 30), [(2, OTHER), (8, None)]);
        // Together they have what was asked for, and not more.
        assert_eq!(clips(&pieces, 15), [(2, OTHER), (3, None)]);
        assert_eq!(clips(&pieces, 6), [(2, None)]);
        // For a second that is missing nobody gets another clip.
        assert_eq!(clips(&pieces, 7), [(2, OTHER)]);
        assert_eq!(clips(&[], 30), []);

        // Back and forth: whatever has a length is a clip.
        pieces[3].format = small;
        assert_eq!(clips(&pieces, 30), [(2, OTHER), (4, OTHER), (1, OTHER), (3, None)]);
        // A size that was there for a moment only is no clip, and nothing ends there.
        pieces[3].until_us = pieces[3].from_us + SEC;
        assert_eq!(clips(&pieces, 30), [(2, OTHER), (4, OTHER), (3, None)]);
        // But the newest is always saved: the key was pressed for it.
        pieces.truncate(9);
        pieces[8].until_us = pieces[8].from_us + SEC / 2;
        assert_eq!(clips(&pieces, 30)[0], (1, OTHER));
    }

    #[test]
    fn what_was_recorded_long_before_the_picture_changed_is_left_out() {
        let mut pieces = with_gaps(&[0, 0, 300 * SEC + 1, 0]);
        for piece in &mut pieces[..3] {
            piece.format.width = 1280;
        }
        assert_eq!(clips(&pieces, 60), [(2, Some(LeftOutWhy::LongGap))]);
        // Not so after a break that a clip would jump over.
        let mut pieces = with_gaps(&[0, 0, 300 * SEC, 0]);
        for piece in &mut pieces[..3] {
            piece.format.width = 1280;
        }
        assert_eq!(clips(&pieces, 60), [(2, Some(LeftOutWhy::OtherFormat)), (3, None)]);
    }

    #[test]
    fn a_piece_without_a_stream_header_continues_the_stream() {
        let headers = |list: &[Option<u32>]| -> Vec<PieceInfo> {
            let mut pieces = with_gaps(&vec![0; list.len() - 1]);
            for (piece, header) in pieces.iter_mut().zip(list) {
                piece.format.header = *header;
            }
            pieces
        };
        for (list, belongs) in [
            (vec![Some(1), None, Some(1), None], 4),
            (vec![Some(1), None, Some(2), None], 3),
            (vec![Some(1), Some(2), None, None], 3),
            (vec![None, None, None], 3),
        ] {
            assert_eq!(newest_footage(headers(&list).iter(), 60 * SEC).0, belongs, "{list:?}");
        }
    }

    #[test]
    fn moving_the_brightness_slider_cuts_nothing_and_the_longest_level_is_named() {
        let mut pieces = with_gaps(&[0; 9]);
        for (piece, nits) in pieces.iter_mut().zip([200.0, 200.0, 200.0, 210.0, 230.0, 260.0]) {
            piece.sdr_white_nits = Some(nits);
        }
        for piece in &mut pieces[6..] {
            piece.sdr_white_nits = Some(320.0);
        }
        let (count, notes) = newest_footage(pieces.iter(), 60 * SEC);
        assert_eq!((count, notes.sdr_white_nits), (10, Some(320.0)));
        assert_eq!(notes.left_out, None);

        for piece in &mut pieces {
            piece.sdr_white_nits = None;
        }
        assert_eq!(newest_footage(pieces.iter(), 60 * SEC).1.sdr_white_nits, None);
    }
}
