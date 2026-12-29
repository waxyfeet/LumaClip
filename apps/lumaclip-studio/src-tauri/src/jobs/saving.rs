//! The jobs that write a clip to the disk: a file for elsewhere, a clip of its own, the
//! edited version in the place of the recording, the same recording in less room.

use super::desk::{colour_note, make_folder, no_place, Asked, Desk, CPU_TONEMAP_NOTE};
use super::files::{remove, replace, NotReplaced, Unfinished};
use super::part::{name_of, picture_of, stamp_of, why};
use super::queue::{Failure, Running, Work};
use super::sending::{none_worked, some_failed};
use super::{ClipEdit, JobResult};
use crate::commands::editor::leave_alone;
use crate::commands::exports::{
    exported_library_codec, library_audio_tracks, library_codec_of_encoder, probed_codec_name, remap_markers,
    remap_nit_timeline,
};
use crate::commands::library::drop_editor_cache;
use anyhow::Context;
use lumaclip_core::chrono::Utc;
use lumaclip_core::{
    resolve_storage_layout, ClipCatalog, ClipOrigin, ClipOverwriteUpdate, ClipRecord, HdrLightStats,
    HighlightMarker, MarkerKind, PerSecondNitSample,
};
use lumaclip_export::shrink::{ShrinkRequest, ShrinkStrength};
use lumaclip_export::stitch::{StitchInput, StitchRequest, StitchResult, StitchTier};
use lumaclip_export::{ExportMode, ExportRequest, ExportResult, OutputOptions};
use serde_json::json;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use uuid::Uuid;

/// As it was recorded, or for normal screens.
fn mode(part: &ClipEdit, as_recorded: bool) -> ExportMode {
    match as_recorded {
        true => ExportMode::LosslessHdr,
        false => ExportMode::GpuToneMapSdr { tonemap: part.tone, use_av1: false },
    }
}

/// The request for a file that stays in the Library: every sound track is still one of its
/// own there, as loud as it was, and the choices for files do not count.
fn for_the_library(desk: &Desk, clip: &ClipRecord, part: &ClipEdit, output: &Path, mode: ExportMode) -> ExportRequest {
    ExportRequest {
        normalize_loudness: false,
        preserve_audio_tracks: true,
        ..desk.request(clip, part, output, mode)
    }
}

/// From this much on it is worth a word that a file holds more than it shows.
const LEAD_TO_TELL_MS: u64 = 100;

/// What to say about a new file. What it holds from before its start is said about clips in
/// the Library as well: they are passed on as they are.
fn notes_on(done: &ExportResult) -> Vec<String> {
    let lead = (done.hidden_lead_ms > LEAD_TO_TELL_MS).then(|| {
        let secs = done.hidden_lead_ms as f64 / 1000.0;
        format!("The file still holds {secs:.1} seconds from before its start. Most players do not show them.")
    });
    lead.into_iter().chain(colour_note(done)).collect()
}

pub(crate) struct SaveFile {
    pub(crate) desk: Arc<Desk>,
    pub(crate) clip: Asked,
    pub(crate) output: OutputOptions,
    /// Nothing is converted, only cut: for a clip without HDR as well.
    pub(crate) keep_hdr: bool,
}

impl Work for SaveFile {
    fn run(&mut self, on: &Running) -> Result<JobResult, Failure> {
        let desk = &self.desk;
        let (clip, part) = desk.clip(&self.clip)?;
        let folder = resolve_storage_layout(&desk.outside.config().buffer.clips_dir).exports_dir;
        make_folder(&folder)?;
        let file = Unfinished::making(&folder);
        let request = ExportRequest {
            output: (!self.keep_hdr).then_some(self.output),
            ..desk.request(&clip, &part, file.path(), mode(&part, self.keep_hdr))
        };
        on.step("Making the file");
        let done = desk.export(&request, on, |p| p)?;

        let facts = desk.facts(file.path());
        let (width, height) = facts.as_ref().map_or(picture_of(&clip, &part), |f| (f.width, f.height));
        let fps = facts.filter(|_| !done.video_stream_copied).map_or(clip.fps, |f| f.fps);
        let place = file.keep_as(&folder, &format!("{}.mp4", name_of(&clip))).map_err(no_place)?;
        desk.mark_as_made(&place);
        Ok(JobResult {
            paths: vec![place.to_string_lossy().into_owned()],
            file_size_bytes: done.file_size_bytes,
            width,
            height,
            fps,
            notes: notes_on(&done),
            ..Default::default()
        })
    }
}

pub(crate) struct SaveAsClip {
    pub(crate) desk: Arc<Desk>,
    pub(crate) clip: Asked,
    pub(crate) keep_hdr: bool,
}

impl Work for SaveAsClip {
    fn run(&mut self, on: &Running) -> Result<JobResult, Failure> {
        let desk = &self.desk;
        let (clip, part) = desk.clip(&self.clip)?;
        let folder = resolve_storage_layout(&desk.outside.config().buffer.clips_dir).clips_dir;
        make_folder(&folder)?;
        let file = Unfinished::making(&folder);
        let as_recorded = self.keep_hdr || !clip.is_hdr;
        let request = for_the_library(desk, &clip, &part, file.path(), mode(&part, as_recorded));
        on.step("Making the clip");
        let done = desk.export(&request, on, |p| p)?;

        let id = Uuid::new_v4().to_string();
        let codec = codec_of(desk, &clip, &done, file.path());
        let stem = clip.file_path.file_stem().map_or(clip.id.clone(), |stem| stem.to_string_lossy().into_owned());
        let place = file.keep_as(&folder, &format!("{stem}_trim_{}.mp4", &id[..8])).map_err(no_place)?;
        let is_hdr = clip.is_hdr && as_recorded;
        let (width, height) = picture_of(&clip, &part);
        let new = ClipRecord {
            id,
            title: format!("{} (Trim)", clip.title.trim_end_matches(" (Trim)")),
            game_name: clip.game_name.clone(),
            game_exe: clip.game_exe.clone(),
            file_path: place.clone(),
            created_at: Utc::now(),
            duration_ms: done.duration_ms,
            width,
            height,
            fps: clip.fps,
            codec,
            is_hdr,
            hdr_stats: clip.hdr_stats,
            mastering_display: clip.mastering_display.filter(|_| is_hdr),
            file_size_bytes: done.file_size_bytes,
            starred: clip.starred,
            tracks: library_audio_tracks(&clip.tracks, &part.tracks),
            markers: remap_markers(&clip.markers, &done),
            nit_timeline: if is_hdr { remap_nit_timeline(&clip.nit_timeline, &done) } else { Vec::new() },
            recorded_at: Some(clip.happened_at()),
            origin: ClipOrigin::Edit,
            source_id: Some(clip.id.clone()),
            moment_ms: clip.moment_ms.and_then(|ms| done.map_source_ms(ms)),
            sdr_white_nits: clip.sdr_white_nits,
            ..Default::default()
        };
        if let Err(why) = desk.catalogue(|db| db.insert_clip(&new)) {
            remove(&place);
            return Err(Failure::try_again(why));
        }
        desk.outside.ask_for_picture(&new.id);
        Ok(result_of(new, notes_on(&done)))
    }
}

/// The codec that the Library shows for a new file.
fn codec_of(desk: &Desk, clip: &ClipRecord, done: &ExportResult, file: &Path) -> lumaclip_core::ClipCodec {
    exported_library_codec(clip.codec, done, || {
        probed_codec_name(file, desk.outside.config().ffmpeg_path.as_deref())
    })
}

fn result_of(clip: ClipRecord, notes: Vec<String>) -> JobResult {
    JobResult {
        paths: vec![clip.file_path.to_string_lossy().into_owned()],
        file_size_bytes: clip.file_size_bytes,
        width: clip.width,
        height: clip.height,
        fps: clip.fps,
        notes,
        clip: Some(clip),
        ..Default::default()
    }
}

fn not_replaced(e: NotReplaced) -> Failure {
    match e {
        NotReplaced::Cancelled => Failure::Cancelled,
        NotReplaced::Because(why) => Failure::try_again(why),
    }
}

/// The edit becomes the recording. An HDR recording stays one, whatever is asked: this is
/// all there is of it.
pub(crate) struct ReplaceOriginal {
    pub(crate) desk: Arc<Desk>,
    pub(crate) clip: Asked,
}

impl Work for ReplaceOriginal {
    fn run(&mut self, on: &Running) -> Result<JobResult, Failure> {
        let desk = &self.desk;
        let (clip, part) = desk.clip(&self.clip)?;
        let new = Unfinished::overwriting(&clip.file_path);
        let request = ExportRequest {
            replaces_original: true,
            ..for_the_library(desk, &clip, &part, new.path(), ExportMode::LosslessHdr)
        };
        on.step("Making the new recording");
        let done = desk.export(&request, on, |p| p)?;

        let codec = codec_of(desk, &clip, &done, new.path());
        let (width, height) = picture_of(&clip, &part);
        let tracks = library_audio_tracks(&clip.tracks, &part.tracks);
        let confirm = || {
            desk.catalogue(|db| {
                // As it is now: a pin or a moment can have been set while the job ran.
                let clip = db.get_clip(&clip.id)?.context("The clip is not in the Library")?;
                let new = ClipOverwriteUpdate {
                    duration_ms: done.duration_ms,
                    width,
                    height,
                    codec,
                    is_hdr: clip.is_hdr,
                    file_size_bytes: done.file_size_bytes,
                    tracks: &tracks,
                    markers: &remap_markers(&clip.markers, &done),
                    nit_timeline: &remap_nit_timeline(&clip.nit_timeline, &done),
                    // It shows the old recording.
                    thumbnail_path: None,
                };
                db.update_clip_after_overwrite(&clip.id, &new)?;
                Ok(clip)
            })
        };
        on.step("Replacing the recording");
        let _until_all_is_done = leave_alone(&clip.id, on.cancel());
        let before = replace(&clip.file_path, new, on.cancel(), confirm).map_err(not_replaced)?;

        // The recording is replaced. What fails from here on is not worth an error: an edit
        // of the old file does not fit the new one and is not used, and a picture that is
        // missing is made when the Library is looked at.
        let _ = desk.catalogue(|db| {
            db.set_moment(&clip.id, before.moment_ms.and_then(|ms| done.map_source_ms(ms)))?;
            db.save_edit(&clip.id, None)
        });
        if let Some(picture) = before.thumbnail_path.filter(|picture| picture.starts_with(&desk.paths.thumbnails_dir)) {
            remove(&picture);
        }
        drop_editor_cache(&desk.paths, &clip.id);
        desk.outside.ask_for_picture(&clip.id);
        let now = desk.catalogue(|db| db.get_clip(&clip.id)).unwrap_or_default().unwrap_or(clip);
        Ok(result_of(now, notes_on(&done)))
    }
}

pub(crate) struct Shrink {
    pub(crate) desk: Arc<Desk>,
    pub(crate) clip_ids: Vec<String>,
    pub(crate) strength: ShrinkStrength,
}

/// What became of one clip that was to get smaller.
struct Shrunk {
    clip: ClipRecord,
    before_bytes: u64,
    /// Why it was left as it was, or what to know about it.
    note: Option<String>,
    is_smaller: bool,
}

impl Shrink {
    fn shrink(&self, id: &str, on: &Running, share: impl Fn(f32) -> f32) -> Result<Shrunk, Failure> {
        let desk = &self.desk;
        let clip = desk.clip_as_it_is(id)?;
        let config = desk.outside.config();
        let new = Unfinished::shrinking(&clip.file_path);
        let request = ShrinkRequest {
            input_path: clip.file_path.clone(),
            output_path: new.path().to_path_buf(),
            strength: self.strength,
            src_is_hdr: clip.is_hdr,
            src_fps: clip.fps,
            supports_av1_hw: desk.outside.has_av1(),
            ffmpeg_override: config.ffmpeg_path,
        };
        let done = desk.outside.shrink(&request, on.cancel(), &mut |p| on.progress(share(p)));
        on.go_on()?;
        let done = done.map_err(|e| Failure::try_again(why(&e)))?;
        let before_bytes = done.source_bytes;
        if !done.written {
            return Ok(Shrunk { clip, before_bytes, note: done.note, is_smaller: false });
        }

        let codec = library_codec_of_encoder(&done.video_encoder, clip.codec);
        let smaller = ClipRecord { file_size_bytes: done.file_size_bytes, codec, ..clip.clone() };
        let (was, is) = (stamp_of(&clip), stamp_of(&smaller));
        let confirm = || {
            desk.catalogue(|db| db.update_clip_after_shrink(id, smaller.file_size_bytes, codec))?;
            // For jobs that wait with a part of this clip: every picture is where it was.
            desk.mark_as_shrunk(id, was, is);
            Ok(())
        };
        let _until_all_is_done = leave_alone(id, on.cancel());
        replace(&clip.file_path, new, on.cancel(), confirm).map_err(not_replaced)?;
        let now = desk.catalogue(|db| {
            let mut now = db.get_clip(id)?.context("The clip is not in the Library")?;
            // What was changed in the editor fits as before, for the same reason.
            if let Some(edit) = now.edit.as_mut().filter(|edit| edit["stamp"] == json!(was)) {
                edit["stamp"] = json!(is);
                db.save_edit(id, Some(edit))?;
            }
            Ok(now)
        });
        drop_editor_cache(&desk.paths, id);
        Ok(Shrunk { clip: now.unwrap_or(smaller), before_bytes, note: done.note, is_smaller: true })
    }
}

impl Work for Shrink {
    fn run(&mut self, on: &Running) -> Result<JobResult, Failure> {
        let clips = self.clip_ids.len();
        let (mut done, mut failures) = (Vec::new(), Vec::new());
        for (n, id) in self.clip_ids.iter().enumerate() {
            on.step(&match clips {
                1 => "Making it smaller".into(),
                _ => format!("Making clip {} of {clips} smaller", n + 1),
            });
            match self.shrink(id, on, |p| (n as f32 + p) / clips as f32) {
                Ok(shrunk) => {
                    if shrunk.is_smaller && clips > 1 {
                        // The job may still be stopped, and this one is done.
                        self.desk.outside.library_changed();
                    }
                    done.push(shrunk);
                }
                Err(Failure::Cancelled) => return Err(Failure::Cancelled),
                Err(failure) => failures.push(failure),
            }
        }
        if done.is_empty() {
            return Err(none_worked(failures, clips));
        }
        let mut notes = said_of(&done, clips);
        notes.extend(some_failed(&failures, clips, "could not be made smaller"));
        let file_size_bytes = done.iter().map(|shrunk| shrunk.clip.file_size_bytes).sum();
        let paths = done.iter().map(|shrunk| shrunk.clip.file_path.to_string_lossy().into_owned()).collect();
        Ok(match done.pop() {
            Some(one) if clips == 1 => result_of(one.clip, notes),
            _ => JobResult { paths, file_size_bytes, notes, ..Default::default() },
        })
    }
}

/// "The clip takes 62.0 MB now, instead of 118.3 MB."
fn said_of(done: &[Shrunk], clips: usize) -> Vec<String> {
    if let ([one], 1) = (done, clips) {
        let sizes = one.is_smaller.then(|| {
            let (now, before) = (size_in_words(one.clip.file_size_bytes), size_in_words(one.before_bytes));
            format!("The clip takes {now} now, instead of {before}.")
        });
        return sizes.into_iter().chain(one.note.clone()).collect();
    }
    let (smaller, as_they_were): (Vec<_>, Vec<_>) = done.iter().partition(|shrunk| shrunk.is_smaller);
    let less: u64 = smaller.iter().map(|s| s.before_bytes.saturating_sub(s.clip.file_size_bytes)).sum();
    let smaller = match smaller.len() {
        0 => None,
        1 => Some(format!("1 clip takes {} less room now.", size_in_words(less))),
        many => Some(format!("{many} clips take {} less room now.", size_in_words(less))),
    };
    let as_they_were = as_they_were.first().map(|first| {
        let why = first.note.as_deref().unwrap_or("They would hardly get smaller.");
        let count = as_they_were.len();
        format!("{count} of {clips} stayed as {}: {why}", if count == 1 { "it was" } else { "they were" })
    });
    smaller.into_iter().chain(as_they_were).collect()
}

/// The way the window writes sizes.
fn size_in_words(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    match bytes as f64 {
        size if size >= 1024.0 * MB => format!("{:.2} GB", size / (1024.0 * MB)),
        size => format!("{:.1} MB", size / MB),
    }
}

pub(crate) struct StitchClips {
    pub(crate) desk: Arc<Desk>,
    pub(crate) clip_ids: Vec<String>,
    pub(crate) title: Option<String>,
    pub(crate) allow_convert: bool,
    pub(crate) delete_originals: bool,
}

fn is_non_video_extension(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "jxr"
                | "bmp"
                | "gif"
                | "svg"
                | "wav"
                | "mp3"
                | "flac"
                | "ogg"
                | "m4a"
                | "txt"
                | "json"
                | "toml"
        )
    })
}

/// Majority `(game_name, game_exe)` across `sources`, tie-breaking by newest `happened_at()`.
fn primary_game<'a>(sources: &'a [ClipRecord]) -> (&'a str, &'a str) {
    let mut counts: Vec<(&'a str, &'a str, usize, lumaclip_core::chrono::DateTime<Utc>)> = Vec::new();
    for clip in sources {
        let key = clip.game_name.as_str();
        let at = clip.happened_at();
        if let Some(entry) = counts.iter_mut().find(|(g, _, _, _)| g.eq_ignore_ascii_case(key)) {
            entry.2 += 1;
            if at > entry.3 {
                entry.3 = at;
            }
        } else {
            counts.push((key, clip.game_exe.as_str(), 1, at));
        }
    }
    counts
        .into_iter()
        .max_by_key(|(_, _, count, latest)| (*count, *latest))
        .map(|(name, exe, _, _)| (name, exe))
        .unwrap_or(("", ""))
}

fn stitched_markers_and_nits(
    sources: &[ClipRecord],
    done: &StitchResult,
) -> (Vec<HighlightMarker>, Vec<PerSecondNitSample>) {
    let mut markers = Vec::new();
    let mut nit_timeline: Vec<PerSecondNitSample> = Vec::new();
    let mut offset_ms: u64 = 0;

    for (idx, src) in sources.iter().enumerate() {
        let seg_ms = done.input_durations_ms.get(idx).copied().unwrap_or(src.duration_ms);
        if idx > 0 {
            let label = if src.has_own_name() && !src.title.trim().is_empty() {
                format!("Clip {} — {}", idx + 1, src.title.trim())
            } else {
                format!("Clip {}", idx + 1)
            };
            markers.push(HighlightMarker {
                id: Uuid::new_v4().to_string(),
                timestamp_ms: offset_ms.min(done.duration_ms),
                kind: MarkerKind::StitchJoin,
                label: Some(label),
            });
        }
        for m in &src.markers {
            let local_ms = m.timestamp_ms.min(seg_ms);
            markers.push(HighlightMarker {
                id: Uuid::new_v4().to_string(),
                timestamp_ms: offset_ms.saturating_add(local_ms).min(done.duration_ms),
                kind: m.kind,
                label: m.label.clone(),
            });
        }
        if done.is_hdr && src.is_hdr {
            let offset_secs = ((offset_ms + 500) / 1000) as u32;
            for sample in &src.nit_timeline {
                let sec_offset = offset_secs.saturating_add(sample.sec_offset);
                if nit_timeline.last().is_some_and(|prev| prev.sec_offset >= sec_offset) {
                    continue;
                }
                nit_timeline.push(PerSecondNitSample { sec_offset, ..*sample });
            }
        }
        offset_ms = offset_ms.saturating_add(seg_ms);
    }
    markers.sort_by_key(|m| m.timestamp_ms);
    (markers, nit_timeline)
}

fn stitch_notes(done: &StitchResult) -> Vec<String> {
    let mut notes = Vec::new();
    match done.tier {
        StitchTier::LosslessCopy => {}
        StitchTier::LosslessVideoAudioPad => {
            notes.push("Video stayed lossless; missing audio lanes were padded with silence.".into());
        }
        StitchTier::ConvertLcd => {
            notes.push("Converted all clips to match the lowest common format.".into());
        }
    }
    if done.tonemap_cpu_fallback {
        notes.push(CPU_TONEMAP_NOTE.into());
    }
    notes
}

struct OriginalsCleanup {
    recycled: u32,
    deleted_for_good: u32,
    failed: u32,
    notes: Vec<String>,
}

/// Strictly post-commit deletion of stitched source clips (no 10s Undo timer, no TidyReceipt).
/// Opens its own catalog connection so slow Recycle Bin shell calls never block `desk.db`.
fn remove_originals_post_commit(desk: &Desk, sources: &[ClipRecord]) -> OriginalsCleanup {
    let mut recycled: u32 = 0;
    let mut deleted_for_good: u32 = 0;
    let mut failed: u32 = 0;
    let mut first_err: Option<String> = None;
    let now = Utc::now();

    let catalog = match ClipCatalog::open(&desk.paths.db_file) {
        Ok(cat) => cat,
        Err(e) => {
            tracing::warn!("Could not open catalog to remove stitched originals: {e:#}");
            return OriginalsCleanup {
                recycled: 0,
                deleted_for_good: 0,
                failed: sources.len() as u32,
                notes: vec![format!(
                    "{} of {} original clips could not be deleted: The Library did not answer.",
                    sources.len(),
                    sources.len()
                )],
            };
        }
    };

    for src in sources {
        let mut remove = |path: &Path| desk.outside.remove_original_file(path);
        match catalog.delete_clip_immediately(&src.id, now, &mut remove) {
            Ok(Some(true)) => {
                recycled += 1;
                drop_editor_cache(&desk.paths, &src.id);
            }
            Ok(Some(false)) => {
                deleted_for_good += 1;
                drop_editor_cache(&desk.paths, &src.id);
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(clip_id = %src.id, "Could not delete stitched original: {e:#}");
                failed += 1;
                if first_err.is_none() {
                    first_err = Some(e.to_string());
                }
            }
        }
    }

    let mut notes = Vec::new();
    match (recycled, deleted_for_good) {
        (1, 0) => notes.push("1 original moved to Recycle Bin.".into()),
        (r, 0) if r > 1 => notes.push(format!("{r} originals moved to Recycle Bin.")),
        (0, 1) => notes.push("1 original deleted for good.".into()),
        (0, d) if d > 1 => notes.push(format!("{d} originals deleted for good.")),
        (r, d) if r > 0 && d > 0 => {
            notes.push(format!("{r} moved to Recycle Bin, {d} deleted for good."));
        }
        _ => {}
    }
    if failed > 0 {
        let reason = first_err.unwrap_or_else(|| "Windows could not remove the file.".into());
        notes.push(format!(
            "{failed} of {} original clips could not be deleted: {reason}",
            sources.len()
        ));
    }

    OriginalsCleanup { recycled, deleted_for_good, failed, notes }
}

impl Work for StitchClips {
    fn run(&mut self, on: &Running) -> Result<JobResult, Failure> {
        let desk = &self.desk;
        if self.clip_ids.len() < 2 {
            return Err(Failure::for_good("Select at least 2 clips to stitch together."));
        }

        let mut sources = Vec::with_capacity(self.clip_ids.len());
        for id in &self.clip_ids {
            let clip = desk.clip_as_it_is(id)?;
            if clip.width == 0
                || clip.height == 0
                || clip.duration_ms == 0
                || is_non_video_extension(&clip.file_path)
            {
                return Err(Failure::for_good(format!(
                    "\"{}\" is not a valid video clip.",
                    clip.title
                )));
            }
            sources.push(clip);
        }

        let folder = resolve_storage_layout(&desk.outside.config().buffer.clips_dir).clips_dir;
        make_folder(&folder)?;
        let file = Unfinished::making(&folder);
        let inputs = sources
            .iter()
            .map(|clip| StitchInput {
                path: clip.file_path.clone(),
                width: clip.width,
                height: clip.height,
                fps: clip.fps,
                codec: clip.codec,
                is_hdr: clip.is_hdr,
                max_cll: clip.hdr_stats.max_cll,
                tracks: clip.tracks.clone(),
            })
            .collect();
        let request = StitchRequest {
            inputs,
            output_path: file.path().to_path_buf(),
            allow_convert: self.allow_convert,
            supports_av1_hw: desk.outside.has_av1(),
            ffmpeg_override: desk.outside.config().ffmpeg_path,
        };

        on.step("Stitching clips");
        let done = desk.outside.stitch(&request, on.cancel(), &mut |p| on.progress(p));
        on.go_on()?;
        let done = done.map_err(|e| {
            if on.cancel().load(Ordering::Relaxed) {
                return Failure::Cancelled;
            }
            let msg = why(&e);
            let is_format_refusal = !self.allow_convert
                && (msg.contains("different video formats")
                    || msg.contains("previously trimmed losslessly"));
            if is_format_refusal {
                Failure::for_good(msg)
            } else {
                Failure::try_again(msg)
            }
        })?;

        let newest = sources
            .iter()
            .max_by_key(|c| c.happened_at())
            .expect("sources has at least 2 clips");
        let (game_name, game_exe) = primary_game(&sources);
        let title = match self.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(custom) => custom.to_string(),
            None => {
                let base = if game_name.trim().is_empty() { "Clip" } else { game_name.trim() };
                format!("{base} ({} clips)", sources.len())
            }
        };

        let id = Uuid::new_v4().to_string();
        let stem = sources[0]
            .file_path
            .file_stem()
            .map_or_else(|| sources[0].id.clone(), |s| s.to_string_lossy().into_owned());
        let place = file
            .keep_as(&folder, &format!("{stem}_stitch_{}.mp4", &id[..8]))
            .map_err(no_place)?;

        let mut hdr_stats = HdrLightStats::default();
        if done.is_hdr {
            for src in sources.iter().filter(|c| c.is_hdr) {
                hdr_stats.merge(src.hdr_stats);
            }
        }
        let mastering_display = done
            .is_hdr
            .then(|| sources.iter().find(|c| c.is_hdr).and_then(|c| c.mastering_display))
            .flatten();
        let sdr_white_nits = done
            .is_hdr
            .then(|| sources.iter().find(|c| c.is_hdr).and_then(|c| c.sdr_white_nits))
            .flatten();
        let (markers, nit_timeline) = stitched_markers_and_nits(&sources, &done);

        let new = ClipRecord {
            id,
            title,
            game_name: game_name.to_string(),
            game_exe: game_exe.to_string(),
            file_path: place.clone(),
            created_at: Utc::now(),
            duration_ms: done.duration_ms,
            width: done.width,
            height: done.height,
            fps: done.fps,
            codec: done.codec,
            is_hdr: done.is_hdr,
            hdr_stats,
            mastering_display,
            file_size_bytes: done.file_size_bytes,
            starred: sources.iter().any(|c| c.starred),
            tracks: done.tracks.clone(),
            markers,
            nit_timeline,
            recorded_at: Some(newest.happened_at()),
            origin: ClipOrigin::Edit,
            source_id: Some(sources[0].id.clone()),
            moment_ms: None,
            sdr_white_nits,
            ..Default::default()
        };

        if let Err(why) = desk.catalogue(|db| db.insert_clip(&new)) {
            remove(&place);
            return Err(Failure::try_again(why));
        }

        // Committed: from here on, never fail or roll back the stitched clip.
        desk.outside.ask_for_picture(&new.id);
        let mut notes = stitch_notes(&done);
        let (deleted_originals, failed_original_deletes) = if self.delete_originals {
            on.step("Removing original clips");
            let cleanup = remove_originals_post_commit(desk, &sources);
            if cleanup.recycled + cleanup.deleted_for_good > 0 {
                desk.outside.library_changed();
            }
            notes.extend(cleanup.notes);
            (
                Some(cleanup.recycled + cleanup.deleted_for_good),
                Some(cleanup.failed),
            )
        } else {
            (None, None)
        };

        Ok(JobResult {
            deleted_originals,
            failed_original_deletes,
            ..result_of(new, notes)
        })
    }
}
