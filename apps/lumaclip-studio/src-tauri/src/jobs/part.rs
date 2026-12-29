//! Which part of a clip a job takes, and what things are called. Rules only: nothing here
//! looks at a file.

use super::{ClipEdit, EditStamp, JobRequest};
use lumaclip_core::chrono::Local;
use lumaclip_core::ClipRecord;
use lumaclip_daemon::health::clock;
use lumaclip_export::{
    compute_crop_rect, compute_discord_fit_plan, compute_kept_segments_ms, DiscordFitPlan, EditOptions,
    ToneMapParams, TrackMixSetting,
};

/// The version of [`ClipEdit`] that the window of this program writes.
const EDIT_VERSION: u32 = 1;

pub(crate) fn stamp_of(clip: &ClipRecord) -> EditStamp {
    EditStamp { file_size_bytes: clip.file_size_bytes, duration_ms: clip.duration_ms }
}

/// The edit that changes nothing: all of the clip, with every track as it was recorded.
fn whole(clip: &ClipRecord) -> ClipEdit {
    ClipEdit {
        v: EDIT_VERSION,
        start_ms: 0,
        end_ms: clip.duration_ms,
        options: EditOptions::default(),
        tracks: clip
            .tracks
            .iter()
            .map(|t| TrackMixSetting { track_index: t.index, muted: false, gain: 1.0, noise_reduction: false })
            .collect(),
        even_loudness: false,
        tone: ToneMapParams::default(),
        stamp: Some(stamp_of(clip)),
    }
}

/// What a job takes of `clip`.
///
/// - An edit that comes with the request is used as it is, or not at all when it was made
///   on a file that has been replaced since. `fits` tells ([`still_fits`]).
/// - `last_secs` counts from the end of the recording and leaves a kept edit out. As long
///   as the clip or longer, it means all of the recording.
/// - Else it is the edit that is kept with the clip, if it was made on this file and this
///   program knows its kind ([`kept_edit`]).
/// - Else it is the whole clip.
pub(crate) fn part_of(
    clip: &ClipRecord,
    edit: Option<&ClipEdit>,
    last_secs: Option<u32>,
    fits: &dyn Fn(EditStamp) -> bool,
) -> Result<ClipEdit, String> {
    let whole = whole(clip);
    let part = match (edit, last_secs) {
        (Some(edit), _) if edit.stamp.is_some_and(|stamp| !fits(stamp)) => return Err(REPLACED.into()),
        (Some(edit), _) => edit.clone(),
        (None, Some(secs)) => {
            ClipEdit { start_ms: clip.duration_ms.saturating_sub(u64::from(secs) * 1000), ..whole }
        }
        (None, None) => kept_edit(clip, fits).unwrap_or(whole),
    };
    if kept_ms(&part) == 0 {
        return Err("Nothing of the clip would be left. Take less of it out.".into());
    }
    Ok(part)
}

/// Adds the tracks that an edit does not name, as they were recorded. The editor did not
/// know of them: they must not be missing without a word.
pub(crate) fn with_every_track(mut part: ClipEdit, clip: &ClipRecord) -> ClipEdit {
    for track in whole(clip).tracks {
        if part.tracks.iter().all(|t| t.track_index != track.track_index) {
            part.tracks.push(track);
        }
    }
    part
}

/// What to say about times that were chosen on another file.
pub(crate) const REPLACED: &str = "The recording of this clip has been replaced since, so the part that was chosen no longer fits it. Open the clip and choose it again.";

/// The window judges by the same rule (`editOf` in `utils/edit.ts`): a job takes what the
/// Library shows. No clip is cut by an edit that is only half understood.
fn kept_edit(clip: &ClipRecord, fits: &dyn Fn(EditStamp) -> bool) -> Option<ClipEdit> {
    let kept = clip.edit.as_ref()?;
    // Reading fills in what is missing, and that would be something the user never chose.
    let parts = ["/options/cut_ranges", "/options/speed", "/tracks", "/tone"];
    let is_complete = parts.iter().all(|part| kept.pointer(part).is_some());
    let known = serde_json::from_value(kept.clone()).ok().filter(|edit: &ClipEdit| edit.v == EDIT_VERSION);
    let Some(mut edit) = known.filter(|_| is_complete) else {
        tracing::warn!("The edit of clip {} is of a kind that this version does not know, and is left out", clip.id);
        return None;
    };
    if !edit.stamp.is_some_and(fits) {
        return None;
    }
    edit.end_ms = edit.end_ms.min(clip.duration_ms);
    // The editor shows such a clip whole.
    (kept_ms(&edit) > 0).then_some(edit)
}

/// How much of the recording an edit keeps.
fn kept_ms(edit: &ClipEdit) -> u64 {
    compute_kept_segments_ms(edit.start_ms, edit.end_ms, &edit.options.cut_ranges)
        .iter()
        .map(|(from, to)| to - from)
        .sum()
}

/// The size of the picture that is left after an edit's crop.
pub(crate) fn picture_of(clip: &ClipRecord, edit: &ClipEdit) -> (u32, u32) {
    let crop = edit.options.crop.as_ref().and_then(|crop| compute_crop_rect(clip.width, clip.height, crop));
    crop.map_or((clip.width, clip.height), |(width, height, _, _)| (width, height))
}

/// How a copy of `part` that fits `limit_mb` will look, or why there is none.
pub(crate) fn plan_of(clip: &ClipRecord, part: &ClipEdit, limit_mb: u32, use_av1: bool) -> Result<DiscordFitPlan, String> {
    let secs = kept_ms(part) as f64 / 1000.0 / f64::from(part.options.speed.clamp(0.5, 2.0));
    let (width, height) = picture_of(clip, part);
    let plan = compute_discord_fit_plan(limit_mb, secs, width, height, clip.fps, use_av1);
    match plan.fits_limit {
        true => Ok(plan),
        false => Err(format!("Too long for {limit_mb} MB. Up to {} works.", clock(plan.max_fit_duration_secs))),
    }
}

/// Whether times that were chosen when the file was `then` fit the file as it is `now`.
/// Making a clip smaller changes nothing but its size, so such steps are followed: `shrunk`
/// has them, from and to, in the order in which they happened.
pub(crate) fn still_fits(then: EditStamp, now: EditStamp, shrunk: &[(EditStamp, EditStamp)]) -> bool {
    now == shrunk.iter().fold(then, |at, &(from, to)| if from == at { to } else { at })
}

/// `text` as (part of) the name of a file: without what Windows does not take, and short
/// enough for every folder. Can be empty.
pub(crate) fn as_file_name(text: &str) -> String {
    let allowed = |c: char| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { ' ' } else { c };
    let name: String = text.chars().map(allowed).collect();
    let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
    // A dot in front hides a file from the Library, and one at the end Windows takes away.
    let name = name.trim_matches(|c| c == ' ' || c == '.').to_string();
    // These are devices, also with an ending: "NUL.mp4" is nothing.
    let device = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let is_port = |start: &str| device.strip_prefix(start).is_some_and(|n| n.chars().count() == 1);
    match matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL") || is_port("COM") || is_port("LPT") {
        true => format!("Clip {name}"),
        false => name,
    }
}

/// What the file of a clip is called outside the Library, without its ending: the name that
/// the user gave the clip, else the game and when it was.
pub(crate) fn name_of(clip: &ClipRecord) -> String {
    let own = if clip.has_own_name() { as_file_name(&clip.title) } else { String::new() };
    if !own.is_empty() {
        return own;
    }
    let game = as_file_name(&clip.game_name);
    let at = clip.happened_at().with_timezone(&Local).format("%Y-%m-%d %H-%M");
    format!("{} {at}", if game.is_empty() { "Clip" } else { &game })
}

/// "Copy for Discord: Hades II, the last 15 s". `channel`: the name of the one that is
/// posted to.
pub(crate) fn title_of(request: &JobRequest, clips: &[ClipRecord], channel: Option<&str>) -> String {
    let what = match request {
        JobRequest::CopyForDiscord { .. } => "Copy for Discord".into(),
        JobRequest::PostToChannel { .. } => format!("Post in {}", channel.unwrap_or("a channel")),
        JobRequest::SaveFile { .. } => "File".into(),
        JobRequest::SaveAsClip { .. } => "New clip".into(),
        JobRequest::ReplaceOriginal { .. } => "Replace the original".into(),
        JobRequest::Shrink { .. } => "Make smaller".into(),
        JobRequest::StitchClips { title: Some(custom), .. } if !custom.trim().is_empty() => {
            return format!("Stitch: {}", custom.trim());
        }
        JobRequest::StitchClips { .. } => "Stitch".into(),
    };
    let of = match clips {
        [clip] if clip.has_own_name() => clip.title.trim().to_string(),
        [clip] => clip.game_name.clone(),
        clips => format!("{} clips", clips.len()),
    };
    let secs = match request {
        JobRequest::CopyForDiscord { last_secs, edit: None, .. }
        | JobRequest::PostToChannel { last_secs, edit: None, .. } => *last_secs,
        _ => None,
    };
    match secs {
        Some(secs) if clips.iter().any(|clip| clip.duration_ms > u64::from(secs) * 1000) => {
            format!("{what}: {of}, the last {secs} s")
        }
        _ => format!("{what}: {of}"),
    }
}

/// What to tell the user about an export that failed. Its own sentences are made for that.
/// Everything else is what FFmpeg or Windows said: that belongs in the log.
pub(crate) fn why(error: &anyhow::Error) -> String {
    let said = error.to_string();
    let is_a_sentence = said.ends_with('.') && !said.contains(['\n', '\\']) && !said.starts_with("FFmpeg");
    if is_a_sentence {
        return said;
    }
    tracing::warn!("A job failed: {error:#}");
    if said.starts_with("Failed to spawn") {
        return "FFmpeg was not found, and LumaClip needs it for this. Choose it in Settings, or install LumaClip again.".into();
    }
    "The new video could not be made. Close other programs that record or stream, and try again.".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use lumaclip_core::chrono::{TimeZone, Utc};
    use lumaclip_core::AudioTrackMeta;
    use lumaclip_export::{AspectPreset, CropSettings, CutRangeMs};
    use serde_json::{json, Value};

    fn clip(secs: u64) -> ClipRecord {
        let track = |index| AudioTrackMeta { index, name: format!("Track {index}"), sample_rate: 48_000, channels: 2 };
        ClipRecord {
            title: "Hades II — Dec 25 21:04".into(),
            game_name: "Hades II".into(),
            created_at: Local.with_ymd_and_hms(2026, 12, 25, 21, 4, 7).unwrap().with_timezone(&Utc),
            duration_ms: secs * 1000,
            width: 2560,
            height: 1440,
            fps: 60,
            file_size_bytes: 1_000_000,
            tracks: vec![track(0), track(1)],
            ..Default::default()
        }
    }

    /// An edit of [`clip`] as the window writes it.
    fn kept(clip: &ClipRecord, change: Value) -> Value {
        let mut edit = json!({
            "v": 1,
            "start_ms": 5_000,
            "end_ms": 20_000,
            "options": { "cut_ranges": [{ "start_ms": 8_000, "end_ms": 9_000 }], "speed": 1, "crop": null, "audio_fade": false, "cut_fade": false },
            "tracks": [{ "track_index": 0, "muted": false, "gain": 1, "noise_reduction": false },
                       { "track_index": 1, "muted": true, "gain": 1, "noise_reduction": true }],
            "even_loudness": true,
            "tone": serde_json::to_value(lumaclip_export::LOOK_VIVID).unwrap(),
            "stamp": { "file_size_bytes": clip.file_size_bytes, "duration_ms": clip.duration_ms },
        });
        for (name, value) in change.as_object().unwrap() {
            edit[name] = value.clone();
        }
        edit
    }

    /// [`part_of`] for a clip that nothing has happened to.
    fn taken(clip: &ClipRecord, edit: Option<&ClipEdit>, last_secs: Option<u32>) -> Result<ClipEdit, String> {
        part_of(clip, edit, last_secs, &|stamp| stamp == stamp_of(clip))
    }

    fn range(part: &ClipEdit) -> (u64, u64) {
        (part.start_ms, part.end_ms)
    }

    fn tracks(part: &ClipEdit) -> Vec<(u8, bool, f32, bool)> {
        part.tracks.iter().map(|t| (t.track_index, t.muted, t.gain, t.noise_reduction)).collect()
    }

    const ALL_AS_RECORDED: [(u8, bool, f32, bool); 2] = [(0, false, 1.0, false), (1, false, 1.0, false)];

    #[test]
    fn without_an_edit_it_is_the_whole_clip_with_all_its_tracks() {
        let part = taken(&clip(30), None, None).unwrap();
        assert_eq!(range(&part), (0, 30_000));
        assert_eq!(tracks(&part), ALL_AS_RECORDED);
        assert_eq!(part.options, EditOptions::default());
        assert!(!part.even_loudness);
    }

    #[test]
    fn the_edit_that_is_kept_with_the_clip_counts() {
        let mut clip = clip(30);
        clip.edit = Some(kept(&clip, json!({})));
        let part = taken(&clip, None, None).unwrap();
        assert_eq!(range(&part), (5_000, 20_000));
        assert_eq!(part.options.cut_ranges, [CutRangeMs { start_ms: 8_000, end_ms: 9_000 }]);
        assert_eq!(tracks(&part), [(0, false, 1.0, false), (1, true, 1.0, true)]);
        assert!(part.even_loudness);
        assert_eq!(json!(part.tone), json!(lumaclip_export::LOOK_VIVID));
    }

    #[test]
    fn an_edit_that_was_kept_for_another_file_does_not() {
        let mut clip = clip(30);
        for stamp in [
            json!({ "file_size_bytes": 999_999, "duration_ms": 30_000 }),
            json!({ "file_size_bytes": 1_000_000, "duration_ms": 29_999 }),
            json!(null),
        ] {
            clip.edit = Some(kept(&clip, json!({ "stamp": stamp })));
            assert_eq!(range(&taken(&clip, None, None).unwrap()), (0, 30_000));
        }
    }

    /// The cases are those of the window's own test (`tests/edit.test.mjs`).
    #[test]
    fn no_clip_is_cut_by_an_edit_that_is_only_half_understood() {
        let mut clip = clip(30);
        let good = kept(&clip, json!({}));
        let without = |name: &str| {
            let mut edit = good.clone();
            edit.as_object_mut().unwrap().remove(name);
            edit
        };
        let options = |options: Value| kept(&clip, json!({ "options": options }));
        let odd = [
            ("a later version", kept(&clip, json!({ "v": 2 }))),
            ("no version", without("v")),
            ("only the stamp", json!({ "v": 1, "stamp": good["stamp"] })),
            ("only the stamp and the times", json!({ "v": 1, "stamp": good["stamp"], "start_ms": 5, "end_ms": 10 })),
            ("no options", without("options")),
            ("other options", options(json!("from a later version"))),
            ("no cuts", options(json!({ "speed": 1 }))),
            ("no speed", options(json!({ "cut_ranges": [] }))),
            ("cuts of another shape", options(json!({ "speed": 1, "cut_ranges": { "0": [1, 2] } }))),
            ("an empty cut", options(json!({ "speed": 1, "cut_ranges": [null] }))),
            ("times as text", kept(&clip, json!({ "start_ms": "0", "end_ms": "100" }))),
            ("no tracks", without("tracks")),
            ("no look", without("tone")),
            ("a word", json!("edit")),
            ("a list", json!([1, 2])),
        ];
        for (what, edit) in odd {
            clip.edit = Some(edit);
            assert_eq!(range(&taken(&clip, None, None).unwrap()), (0, 30_000), "{what}");
        }
        clip.edit = Some(good);
        assert_eq!(range(&taken(&clip, None, None).unwrap()), (5_000, 20_000));
    }

    #[test]
    fn the_last_seconds_count_from_the_end_of_the_recording() {
        let mut clip = clip(30);
        clip.edit = Some(kept(&clip, json!({})));
        let part = taken(&clip, None, Some(15)).unwrap();
        assert_eq!(range(&part), (15_000, 30_000));
        assert_eq!(part.options, EditOptions::default());
        assert_eq!(tracks(&part), ALL_AS_RECORDED);
        for as_long_or_longer in [30, 31, u32::MAX] {
            assert_eq!(range(&taken(&clip, None, Some(as_long_or_longer)).unwrap()), (0, 30_000));
        }
    }

    #[test]
    fn an_edit_that_comes_with_the_request_is_used_as_it_is() {
        let mut clip = clip(30);
        clip.edit = Some(kept(&clip, json!({ "start_ms": 0 })));
        let sent: ClipEdit = serde_json::from_value(kept(&clip, json!({ "start_ms": 7_123 }))).unwrap();
        for last_secs in [None, Some(10)] {
            let part = taken(&clip, Some(&sent), last_secs).unwrap();
            assert_eq!(json!(part), json!(sent));
        }
    }

    #[test]
    fn an_edit_of_a_file_that_was_replaced_is_refused_and_one_of_a_bigger_file_is_not() {
        let mut clip = clip(30);
        let sent: ClipEdit = serde_json::from_value(kept(&clip, json!({}))).unwrap();
        clip.edit = Some(json!(sent));
        clip.file_size_bytes = 500_000;
        assert_eq!(taken(&clip, Some(&sent), None).unwrap_err(), REPLACED);
        assert_eq!(range(&taken(&clip, None, None).unwrap()), (0, 30_000));
        // The clip was only made smaller since.
        let shrunk = [(sent.stamp.unwrap(), stamp_of(&clip))];
        let fits = |stamp| still_fits(stamp, stamp_of(&clip), &shrunk);
        assert_eq!(range(&part_of(&clip, Some(&sent), None, &fits).unwrap()), (5_000, 20_000));
        assert_eq!(range(&part_of(&clip, None, None, &fits).unwrap()), (5_000, 20_000));
    }

    #[test]
    fn a_track_that_an_edit_does_not_name_is_not_lost() {
        let clip = clip(30);
        let one = json!([{ "track_index": 1, "muted": true, "gain": 1, "noise_reduction": false }]);
        let sent: ClipEdit = serde_json::from_value(kept(&clip, json!({ "tracks": one }))).unwrap();
        let part = with_every_track(sent, &clip);
        assert_eq!(tracks(&part), [(1, true, 1.0, false), (0, false, 1.0, false)]);
    }

    #[test]
    fn nothing_left_is_said_and_a_kept_edit_of_nothing_is_none() {
        let mut clip = clip(30);
        let options = json!({ "cut_ranges": [{ "start_ms": 0, "end_ms": 30_000 }], "speed": 1 });
        let nothing = kept(&clip, json!({ "options": options }));
        let sent: ClipEdit = serde_json::from_value(nothing.clone()).unwrap();
        assert!(taken(&clip, Some(&sent), None).is_err());
        clip.edit = Some(nothing);
        assert_eq!(range(&taken(&clip, None, None).unwrap()), (0, 30_000));
    }

    #[test]
    fn too_long_says_up_to_which_length_it_works() {
        let long = clip(1200);
        let whole = taken(&long, None, None).unwrap();
        let said = plan_of(&long, &whole, 20, false).unwrap_err();
        let secs = compute_discord_fit_plan(20, 1200.0, 2560, 1440, 60, false).max_fit_duration_secs;
        assert_eq!(said, format!("Too long for 20 MB. Up to {} works.", clock(secs)));
        // And that length does.
        let up_to = taken(&long, None, Some(secs)).unwrap();
        assert!(plan_of(&long, &up_to, 20, false).is_ok());
    }

    #[test]
    fn the_plan_is_for_what_comes_out() {
        let clip = clip(60);
        let mut part = taken(&clip, None, None).unwrap();
        part.options.speed = 2.0;
        part.options.cut_ranges = vec![CutRangeMs { start_ms: 0, end_ms: 20_000 }];
        part.options.crop = Some(CropSettings { aspect: AspectPreset::Ratio9x16, pan_x: 0.5, pan_y: 0.5 });
        assert_eq!(picture_of(&clip, &part), (810, 1440));
        assert_eq!(
            plan_of(&clip, &part, 20, false).unwrap(),
            compute_discord_fit_plan(20, 20.0, 810, 1440, 60, false)
        );
    }

    #[test]
    fn times_fit_after_making_smaller_but_not_after_replacing() {
        let stamp = |size, ms| EditStamp { file_size_bytes: size, duration_ms: ms };
        let (first, small, smaller) = (stamp(900, 60_000), stamp(600, 60_000), stamp(300, 60_000));
        assert!(still_fits(first, first, &[]));
        let steps = [(first, small), (small, smaller)];
        assert!(still_fits(first, smaller, &steps));
        assert!(still_fits(small, smaller, &steps));
        assert!(!still_fits(smaller, small, &steps), "that file is gone");
        // Only the sound was changed: as long as before, but another file.
        assert!(!still_fits(first, stamp(800, 60_000), &steps));
        assert!(!still_fits(first, stamp(900, 59_000), &[]));
    }

    #[test]
    fn a_file_is_called_what_the_user_called_the_clip() {
        let mut clip = clip(30);
        assert_eq!(name_of(&clip), "Hades II 2026-12-25 21-04");
        for (title, name) in [
            ("Ori: the \"last\" escape?", "Ori the last escape"),
            ("  a\tb \n c  ", "a b c"),
            ("..\\..\\windows/system32", "windows system32"),
            (".hidden.", "hidden"),
            ("nul", "Clip nul"),
            ("COM1.old", "Clip COM1.old"),
            ("Comet", "Comet"),
            ("Boss \u{1F3AE} weg", "Boss \u{1F3AE} weg"),
        ] {
            clip.title = title.into();
            assert_eq!(name_of(&clip), name);
        }
        clip.title = "x".repeat(300);
        assert_eq!(name_of(&clip).len(), 80);
        // Nothing of it can be the name of a file.
        clip.title = "???".into();
        assert_eq!(name_of(&clip), "Hades II 2026-12-25 21-04");
        clip.game_name = "::".into();
        assert_eq!(name_of(&clip), "Clip 2026-12-25 21-04");
    }

    #[test]
    fn a_job_is_called_what_it_does_and_with_which_clip() {
        let copy = |last_secs| JobRequest::CopyForDiscord { clip_ids: Vec::new(), last_secs, edit: None, limit_mb: None };
        let mut named = clip(30);
        named.title = "Boss without a hit".into();
        assert_eq!(title_of(&copy(Some(15)), &[clip(30)], None), "Copy for Discord: Hades II, the last 15 s");
        assert_eq!(title_of(&copy(Some(30)), &[clip(30)], None), "Copy for Discord: Hades II");
        assert_eq!(title_of(&copy(None), &[named.clone(), clip(9)], None), "Copy for Discord: 2 clips");
        let post = JobRequest::PostToChannel {
            clip_ids: Vec::new(),
            last_secs: None,
            edit: None,
            limit_mb: None,
            webhook_id: "w".into(),
            caption: String::new(),
        };
        assert_eq!(title_of(&post, &[named], Some("#clips")), "Post in #clips: Boss without a hit");
    }

    #[test]
    fn what_ffmpeg_says_is_not_shown() {
        for ours in [
            "The drive is full. Free some space and try again. The clip is as it was.",
            "This clip can only be read up to 0:12, so the new file was not kept.",
        ] {
            assert_eq!(why(&anyhow!(ours)), ours);
        }
        for theirs in [
            anyhow!("FFmpeg exited with exit code: 1: [h264_nvenc @ 0x1] Generic error in an external library."),
            anyhow!("C:\\Clips\\Hades.mp4: Invalid data found."),
            anyhow!("Access is denied. (os error 5)").context("could not create the folder"),
        ] {
            assert!(why(&theirs).ends_with("and try again."), "{}", why(&theirs));
        }
        assert!(why(&anyhow!("program not found").context("Failed to spawn ffmpeg.exe")).starts_with("FFmpeg was not found"));
    }
}
