//! The jobs that write a clip to the disk: a file for elsewhere, a clip of its own, the
//! edited version in the place of the recording, the same recording in less room.

use super::desk::{colour_note, make_folder, no_place, Asked, Desk};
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
use lumaclip_core::{resolve_storage_layout, ClipOrigin, ClipOverwriteUpdate, ClipRecord};
use lumaclip_export::shrink::{ShrinkRequest, ShrinkStrength};
use lumaclip_export::{ExportMode, ExportRequest, ExportResult, OutputOptions};
use serde_json::json;
use std::path::Path;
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
