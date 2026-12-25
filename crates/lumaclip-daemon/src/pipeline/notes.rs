//! What there is to say about a clip when it is saved: short pieces that can stand after
//! "Saved", the most important first. A clip that is what the player expects gets none.

use super::*;
use crate::health::clock;
use lumaclip_buffer::{LeftOutWhy, ReplayNotes};

/// Nobody reads more than this in a balloon beside a game.
const MOST_NOTES: usize = 3;

/// A replay begins where a piece of footage begins, so its length is never exact.
const CLOSE_ENOUGH_MS: u64 = 2_000;

/// How long before a clip begins the recording may have been started and still count as
/// "only just": getting the picture going takes a few seconds.
const ONLY_JUST_MS: i64 = 10_000;

/// Notes on a replay of `asked_secs`, which became `clips`. What was recorded last is what
/// the key was pressed for: when that is missing, nothing matters more.
pub(super) fn on_a_replay(
    clips: &[SavedClip],
    asked_secs: u32,
    footage: &Footage,
    replay: &ReplayNotes,
) -> Vec<String> {
    let missing_end = (replay.lost_at_end_ms > 0).then(|| match seconds(replay.lost_at_end_ms) {
        1 => "without the last second".to_string(),
        _ => format!("without the last {}", in_words(replay.lost_at_end_ms)),
    });
    let notes = missing_end
        .into_iter()
        .chain(unreadable(clips.iter().map(|clip| clip.unreadable_ms).sum()))
        .chain(shorter_than_asked(clips, asked_secs, footage, replay))
        .chain(more_clips(clips))
        .chain(without(&footage.silent))
        .chain(left_out(clips, &footage.gaps));
    notes.take(MOST_NOTES).collect()
}

/// Notes on a manual recording, which became `clips`. `ended_early`: why, when it was not
/// the player who stopped it.
pub(super) fn on_a_recording(
    clips: &[SavedClip],
    footage: &Footage,
    ended_early: Option<&str>,
) -> Vec<String> {
    let notes = ended_early
        .map(|why| format!("it ends early: {}", as_a_reason(why)))
        .into_iter()
        .chain(unreadable(clips.iter().map(|clip| clip.unreadable_ms).sum()))
        .chain(more_clips(clips))
        .chain(without(&footage.silent))
        .chain(left_out(clips, &footage.gaps));
    notes.take(MOST_NOTES).collect()
}

/// Notes on a recording that was found again later. `lost_ms`: how much of it is damaged.
/// `kept_in`: the folder that the damaged recording itself is in now.
pub(super) fn on_a_found_recording(
    clips: &[SavedClip],
    lost_ms: u64,
    kept_in: Option<&Path>,
) -> Vec<String> {
    let recorded = clips.last().map(|clip| {
        let at = clip.ended_at.with_timezone(&chrono::Local);
        format!("recorded on {}", at.format("%b %d at %H:%M"))
    });
    let notes = unreadable(lost_ms)
        .into_iter()
        .chain(kept_in.map(|dir| format!("the damaged recording is kept in {}", dir.display())))
        .chain(more_clips(clips))
        .chain(recorded);
    notes.take(MOST_NOTES).collect()
}

/// Why there is nothing at all in a recording that was started and stopped.
pub(super) fn why_empty(footage: &Footage) -> String {
    let longest = footage.gaps.iter().max_by_key(|gap| gap.to - gap.from);
    longest.map_or("no pictures arrived in that time".into(), |gap| as_a_reason(&gap.reason))
}

fn unreadable(ms: u64) -> Option<String> {
    (ms > 0).then(|| format!("{} of it could not be read", in_words(ms)))
}

/// All of them together: what the clips do not have, nobody gets.
fn shorter_than_asked(
    clips: &[SavedClip],
    asked_secs: u32,
    footage: &Footage,
    replay: &ReplayNotes,
) -> Option<String> {
    let saved_ms = clips.iter().map(|clip| clip.duration_ms).sum::<u64>();
    if saved_ms + CLOSE_ENOUGH_MS >= u64::from(asked_secs) * 1000 {
        return None;
    }
    let lengths = format!("{} of {}", clock(seconds(saved_ms) as u32), clock(asked_secs));
    let begins = clips.iter().map(SavedClip::began_at).min()?;
    let just_started = |began: DateTime<Utc>| (begins - began).num_milliseconds() < ONLY_JUST_MS;
    let why = match replay.left_out.map(|left_out| left_out.why) {
        Some(LeftOutWhy::OtherFormat) => "the picture settings changed just before",
        Some(LeftOutWhy::LongGap) => "nothing was recorded for a while before that",
        None if footage.began.is_some_and(just_started) => "the recording had only just started",
        None => return Some(lengths),
    };
    Some(format!("{lengths}: {why}"))
}

fn without(silent: &[String]) -> Option<String> {
    let (last, others) = silent.split_last()?;
    Some(match others {
        [] => format!("without {last}"),
        _ => format!("without {} and {last}", others.join(", ")),
    })
}

fn more_clips(clips: &[SavedClip]) -> Option<String> {
    let more = match clips.len() {
        0 | 1 => return None,
        2 => "and 1 more clip".to_string(),
        n => format!("and {} more clips", n - 1),
    };
    Some(format!("{more}: the picture settings changed on the way"))
}

/// The breaks that `clips` jump over, added up for each reason that is known, the longest
/// first.
fn left_out(clips: &[SavedClip], gaps: &[SessionGap]) -> Vec<String> {
    let mut reasons: Vec<(String, u64)> = Vec::new();
    for (from, to) in clips.iter().flat_map(SavedClip::breaks) {
        let overlap = |gap: &&SessionGap| (gap.to.min(to) - gap.from.max(from)).num_milliseconds();
        let gap = gaps.iter().filter(|gap| overlap(gap) > 0).max_by_key(overlap);
        let why = gap.map_or("nothing was recorded then".into(), |gap| as_a_reason(&gap.reason));
        let ms = (to - from).num_milliseconds().max(0) as u64;
        match reasons.iter_mut().find(|(known, _)| *known == why) {
            Some((_, sum)) => *sum += ms,
            None => reasons.push((why, ms)),
        }
    }
    reasons.sort_by_key(|(_, ms)| std::cmp::Reverse(*ms));
    let note = |(why, ms): (String, u64)| {
        let are = if seconds(ms) == 1 { "is" } else { "are" };
        format!("{} {are} left out: {why}", in_words(ms))
    };
    reasons.into_iter().map(note).collect()
}

/// A reason as it is shown while it lasts ("Hidden while 1Password is on screen", "Paused",
/// "D: is full."), told afterwards and in the middle of a sentence.
fn as_a_reason(told: &str) -> String {
    let told = told.trim_end_matches('.');
    let hidden = told.strip_prefix("Hidden while ");
    if let Some(app) = hidden.and_then(|rest| rest.strip_suffix(" is on screen")) {
        return format!("{app} was on screen");
    }
    if told == "Paused" {
        return "it was paused".into();
    }
    // Names keep their capital letter.
    match told.split_once(' ') {
        Some((first @ ("A" | "An" | "The"), rest)) => format!("{} {rest}", first.to_lowercase()),
        _ => told.to_string(),
    }
}

/// Never 0: whoever asks has something to tell.
fn seconds(ms: u64) -> u64 {
    ((ms + 500) / 1000).max(1)
}

pub(super) fn in_words(ms: u64) -> String {
    match seconds(ms) {
        1 => "1 second".into(),
        secs @ ..=99 => format!("{secs} seconds"),
        secs => format!("{} minutes", (secs + 30) / 60),
    }
}
