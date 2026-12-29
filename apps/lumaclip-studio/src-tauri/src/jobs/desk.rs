//! What the jobs work with: the catalogue, and everything outside it.

use super::part::{self, part_of, stamp_of, still_fits, with_every_track, REPLACED};
use super::queue::{Failure, Running};
use super::{ClipEdit, EditStamp};
use crate::commands::discord::secret_name;
use crate::commands::editor::editor_track_count;
use crate::commands::exports::cached_supports_av1_hw;
use crate::commands::extras::{why_away, VideoFacts};
use lumaclip_core::{is_safe_id, AppConfig, AudioTrackMeta, ClipCatalog, ClipRecord, LumaClipPaths};
use lumaclip_daemon::RecorderHandle;
use lumaclip_export::shrink::{run_shrink_cancellable, ShrinkRequest, ShrinkResult};
use lumaclip_export::stitch::{run_stitch_cancellable, StitchRequest, StitchResult};
use lumaclip_export::{
    clipboard_number, copy_files_to_clipboard_if, resolve_ffmpeg_binary, run_export_cancellable, ExportMode,
    ExportRequest, ExportResult,
};
use lumaclip_upload::{discord, load_secret, DiscordError, Posted, Sending};
use std::collections::HashSet;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tauri::{AppHandle, Emitter};

/// The parts of the program and of the world that jobs put to work. The tests have others,
/// without a graphics card, a clipboard and Discord.
pub(crate) trait Outside: Send + Sync {
    fn config(&self) -> AppConfig;
    fn has_av1(&self) -> bool;
    fn export(
        &self,
        request: &ExportRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32),
    ) -> anyhow::Result<ExportResult>;
    fn shrink(
        &self,
        request: &ShrinkRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32),
    ) -> anyhow::Result<ShrinkResult>;
    fn stitch(
        &self,
        request: &StitchRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32),
    ) -> anyhow::Result<StitchResult>;
    /// Moves a source clip file to the Recycle Bin (or deletes it for good if its drive has no bin).
    /// Returns `Ok(true)` if moved to the Recycle Bin, `Ok(false)` if deleted for good.
    fn remove_original_file(&self, path: &Path) -> anyhow::Result<bool>;
    /// What is on the clipboard has another one after every change. 0: Windows does not say.
    fn clipboard_number(&self) -> u32;
    /// Puts files there if `may` agrees, which hears the number of what is there now. Gives the
    /// number before and after, `None` when it did not agree.
    fn put_on_clipboard(&self, files: &[&Path], may: &dyn Fn(u32) -> bool) -> anyhow::Result<Option<(u32, u32)>>;
    /// The secret address of a channel; `None` when Windows has none for it.
    fn address_of(&self, channel_id: &str) -> anyhow::Result<Option<String>>;
    fn server_of(&self, address: &str, cancel: &AtomicBool) -> Result<Option<String>, DiscordError>;
    fn post(
        &self,
        address: &str,
        file: &Path,
        text: &str,
        cancel: &AtomicBool,
        tell: &mut dyn FnMut(Sending),
    ) -> Result<Posted, DiscordError>;
    /// Has the picture of a clip made (again).
    fn ask_for_picture(&self, clip_id: &str);
    /// The window reads its Library again. The end of a job that is done tells it by itself.
    fn library_changed(&self);
}

/// LumaClip itself.
pub(crate) struct Program {
    pub(crate) app: AppHandle,
    pub(crate) recorder: Arc<RecorderHandle>,
}

impl Outside for Program {
    fn config(&self) -> AppConfig {
        self.recorder.config.read().clone()
    }

    fn has_av1(&self) -> bool {
        cached_supports_av1_hw()
    }

    fn export(
        &self,
        request: &ExportRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32),
    ) -> anyhow::Result<ExportResult> {
        run_export_cancellable(request, cancel, progress)
    }

    fn shrink(
        &self,
        request: &ShrinkRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32),
    ) -> anyhow::Result<ShrinkResult> {
        run_shrink_cancellable(request, cancel, progress)
    }

    fn stitch(
        &self,
        request: &StitchRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32),
    ) -> anyhow::Result<StitchResult> {
        run_stitch_cancellable(request, cancel, progress)
    }

    fn remove_original_file(&self, path: &Path) -> anyhow::Result<bool> {
        let for_good = !lumaclip_daemon::recycle::has_recycle_bin(path);
        lumaclip_daemon::recycle::remove_as_told(path, for_good)
    }

    fn clipboard_number(&self) -> u32 {
        clipboard_number()
    }

    fn put_on_clipboard(&self, files: &[&Path], may: &dyn Fn(u32) -> bool) -> anyhow::Result<Option<(u32, u32)>> {
        copy_files_to_clipboard_if(files, may)
    }

    fn address_of(&self, channel_id: &str) -> anyhow::Result<Option<String>> {
        load_secret(&secret_name(channel_id))
    }

    fn server_of(&self, address: &str, cancel: &AtomicBool) -> Result<Option<String>, DiscordError> {
        discord::server_of(address, cancel)
    }

    fn post(
        &self,
        address: &str,
        file: &Path,
        text: &str,
        cancel: &AtomicBool,
        tell: &mut dyn FnMut(Sending),
    ) -> Result<Posted, DiscordError> {
        // Whoever reads the channel can see the name of the file. The text says what it is.
        discord::post(address, file, "clip.mp4", text, cancel, tell)
    }

    fn ask_for_picture(&self, clip_id: &str) {
        self.recorder.thumbnails.request(clip_id);
    }

    fn library_changed(&self) {
        let _ = self.app.emit("library-reconciled", 0);
    }
}

/// A clip of a job as it was when the job was asked for: which file it had, and which part
/// of it is wanted. The times of the part are times of that file.
#[derive(Debug, Clone)]
pub(crate) struct Asked {
    pub(crate) id: String,
    stamp: EditStamp,
    pub(crate) part: Result<ClipEdit, String>,
}

pub(crate) struct Desk {
    pub(crate) paths: LumaClipPaths,
    db: Arc<Mutex<ClipCatalog>>,
    pub(crate) outside: Box<dyn Outside>,
    /// The clips that were made smaller since LumaClip started: see [`still_fits`].
    shrunk: Mutex<Vec<(String, EditStamp, EditStamp)>>,
    /// Files that jobs have made since then.
    made: Mutex<HashSet<PathBuf>>,
    /// The number of the clipboard before and after each copy that a job has put there.
    copied: Mutex<Vec<(u32, u32)>>,
}

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Desk {
    pub(crate) fn new(paths: LumaClipPaths, db: Arc<Mutex<ClipCatalog>>, outside: Box<dyn Outside>) -> Self {
        Self { paths, db, outside, shrunk: Mutex::default(), made: Mutex::default(), copied: Mutex::default() }
    }

    /// Something short with the catalogue. A crash in the middle of it ends the job, but
    /// does not leave the catalogue locked for the rest of the program.
    pub(crate) fn catalogue<T>(&self, ask: impl FnOnce(&ClipCatalog) -> anyhow::Result<T>) -> Result<T, String> {
        let db = lock(&self.db);
        let answer = catch_unwind(AssertUnwindSafe(|| ask(&db)));
        drop(db);
        answer.unwrap_or_else(|crash| resume_unwind(crash)).map_err(|e| {
            tracing::warn!("A job could not use the catalogue: {e:#}");
            "The Library did not answer. Try again.".into()
        })
    }

    /// The number of what is on the clipboard, and not one from the middle of a job's copy.
    pub(crate) fn clipboard_number(&self) -> u32 {
        let _copied = lock(&self.copied);
        self.outside.clipboard_number()
    }

    /// Puts files on the clipboard. `false`: somebody has copied something else since it had
    /// the number `since`, and that stays there. Copies that other jobs put there do not
    /// count: they were asked for first.
    pub(crate) fn put_on_clipboard(&self, files: &[&Path], since: u32) -> anyhow::Result<bool> {
        let mut copied = lock(&self.copied);
        let may = |now| is_as_jobs_left_it(since, now, &copied);
        let done = self.outside.put_on_clipboard(files, &may)?;
        copied.extend(done);
        Ok(done.is_some())
    }

    pub(crate) fn mark_as_made(&self, file: &Path) {
        lock(&self.made).insert(file.to_path_buf());
    }

    pub(crate) fn has_made(&self, file: &Path) -> bool {
        lock(&self.made).contains(file)
    }

    pub(crate) fn mark_as_shrunk(&self, id: &str, from: EditStamp, to: EditStamp) {
        lock(&self.shrunk).push((id.into(), from, to));
    }

    /// Whether times from when the clip's file was `then` fit the clip as it is.
    fn fits(&self, clip: &ClipRecord, then: EditStamp) -> bool {
        let shrunk = lock(&self.shrunk);
        let steps: Vec<_> = shrunk.iter().filter(|(id, ..)| *id == clip.id).map(|&(_, from, to)| (from, to)).collect();
        still_fits(then, stamp_of(clip), &steps)
    }

    fn find(&self, id: &str) -> Result<Option<ClipRecord>, String> {
        self.catalogue(|db| db.get_clip(id))
    }

    /// Looks a clip up when a job is asked for. What is wanted of it is settled now: what
    /// the user changes in the editor afterwards is not part of this job.
    pub(crate) fn ask_for(
        &self,
        id: &str,
        edit: Option<&ClipEdit>,
        last_secs: Option<u32>,
    ) -> Result<(Asked, ClipRecord), String> {
        if !is_safe_id(id) {
            return Err("Invalid clip_id".into());
        }
        let clip = self.find(id)?.ok_or(GONE)?;
        let part = part_of(&clip, edit, last_secs, &|stamp| self.fits(&clip, stamp));
        Ok((Asked { id: id.into(), stamp: stamp_of(&clip), part }, clip))
    }

    /// The clip when its turn has come, and the part of it that was asked for.
    pub(crate) fn clip(&self, asked: &Asked) -> Result<(ClipRecord, ClipEdit), Failure> {
        let part = asked.part.clone().map_err(Failure::for_good)?;
        let clip = self.clip_as_it_is(&asked.id)?;
        if !self.fits(&clip, asked.stamp) {
            return Err(Failure::for_good(REPLACED));
        }
        let part = with_every_track(part, &clip);
        Ok((clip, part))
    }

    pub(crate) fn clip_as_it_is(&self, id: &str) -> Result<ClipRecord, Failure> {
        let found = self.find(id).map_err(Failure::try_again)?;
        let mut clip = found.ok_or_else(|| Failure::for_good(GONE))?;
        if !clip.file_path.is_file() {
            return Err(Failure::try_again(why_away(&clip)));
        }
        if clip.tracks.is_empty() {
            // The entry of an early version does not know its tracks, or there are none.
            let count = editor_track_count(&clip, || self.outside.config().ffmpeg_path);
            let track = |index| AudioTrackMeta {
                index,
                name: format!("Track {}", index + 1),
                sample_rate: 48_000,
                channels: 2,
            };
            clip.tracks = (0..count as u8).map(track).collect();
        }
        Ok(clip)
    }

    /// The request for a file for others: one sound track that has all of them.
    pub(crate) fn request(&self, clip: &ClipRecord, part: &ClipEdit, output: &Path, mode: ExportMode) -> ExportRequest {
        ExportRequest {
            input_path: clip.file_path.clone(),
            output_path: output.to_path_buf(),
            start_ms: part.start_ms,
            end_ms: part.end_ms,
            src_width: clip.width,
            src_height: clip.height,
            src_fps: clip.fps,
            src_is_hdr: clip.is_hdr,
            src_max_cll: clip.hdr_stats.max_cll,
            tracks: part.tracks.clone(),
            mode,
            normalize_loudness: part.even_loudness,
            ffmpeg_override: self.outside.config().ffmpeg_path,
            edits: part.options.clone(),
            supports_av1_hw: self.outside.has_av1(),
            preserve_audio_tracks: false,
            output: None,
            replaces_original: false,
            src_video: None,
        }
    }

    /// Runs an export. `share` makes the progress of the job from that of the export.
    pub(crate) fn export(
        &self,
        request: &ExportRequest,
        on: &Running,
        share: impl Fn(f32) -> f32,
    ) -> Result<ExportResult, Failure> {
        // A copy that came out too big is encoded again. The bar does not run back for it.
        let mut furthest = 0f32;
        let done = self.outside.export(request, on.cancel(), &mut |p| {
            furthest = furthest.max(p);
            on.progress(share(furthest));
        });
        on.go_on()?;
        done.map_err(|e| Failure::try_again(part::why(&e)))
    }

    /// What a new file says about itself.
    pub(crate) fn facts(&self, file: &Path) -> Option<VideoFacts> {
        let ffmpeg = resolve_ffmpeg_binary(self.outside.config().ffmpeg_path.as_deref()).ok()?;
        VideoFacts::read(&ffmpeg, file).ok()?
    }
}

/// Whether only `copied` leads from one number of the clipboard to the other. Without a number
/// there is nothing to go by.
fn is_as_jobs_left_it(since: u32, now: u32, copied: &[(u32, u32)]) -> bool {
    let left = copied.iter().fold(since, |at, &(before, after)| if at == before { after } else { at });
    since == 0 || now == 0 || now == left
}

const GONE: &str = "This clip is no longer in the Library.";

/// Makes a folder that jobs write to.
pub(crate) fn make_folder(folder: &Path) -> Result<(), Failure> {
    std::fs::create_dir_all(folder).map_err(|e| {
        tracing::warn!("'{}' could not be made: {e}", folder.display());
        Failure::try_again(match ClipCatalog::offline_drive(folder) {
            Some(drive) => format!(
                "{drive} is not connected, and that is where the file goes. Connect it, or choose another clips folder in Settings."
            ),
            None => format!("Windows did not let LumaClip make the folder {}.", folder.display()),
        })
    })
}

/// A finished file could not be given its name.
pub(crate) fn no_place(e: std::io::Error) -> Failure {
    tracing::warn!("A finished file could not get its name: {e}");
    Failure::try_again("Windows did not let LumaClip put the new file into its folder. Try again.")
}

/// Note for outputs whose HDR tone-mapping fell back from GPU to CPU.
pub(crate) const CPU_TONEMAP_NOTE: &str =
    "The graphics card could not work out the colours, so the processor did. They can look a little different.";

/// What to say about a file whose HDR colours the processor had to work out.
pub(crate) fn colour_note(done: &ExportResult) -> Option<String> {
    done.tonemap_cpu_fallback.then(|| CPU_TONEMAP_NOTE.into())
}
