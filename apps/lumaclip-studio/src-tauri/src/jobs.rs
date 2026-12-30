//! Work that goes on after the click: copies for Discord, posts, files, shrinking.
//!
//! A job belongs to the program, not to the window: it finishes when the window is closed,
//! a second one waits for the first instead of cancelling it, and a failed one can be
//! tried again. The list is kept in memory only; what is unfinished when LumaClip quits is
//! gone, which is why quitting asks first ([`Jobs::unfinished`]).

pub(crate) mod copies;
mod desk;
pub(crate) mod files;
pub(crate) mod part;
mod queue;
mod saving;
mod sending;
#[cfg(test)]
mod tests;

use crate::*;
use copies::Copies;
use desk::{Asked, Desk, Program};
use queue::{NewJob, Queue, Work};
use std::collections::HashSet;
use std::sync::OnceLock;
use tauri::Manager;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// The editor's work on a clip, as the window sends it and as it is kept with the clip
/// (`ClipRecord::edit`). `ClipEdit` in `types.ts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ClipEdit {
    #[serde(default)]
    pub(crate) v: u32,
    pub(crate) start_ms: u64,
    pub(crate) end_ms: u64,
    #[serde(default)]
    pub(crate) options: EditOptions,
    #[serde(default)]
    pub(crate) tracks: Vec<TrackMixSetting>,
    /// Quiet clips louder and loud ones quieter, to what players are used to.
    #[serde(default)]
    pub(crate) even_loudness: bool,
    #[serde(default)]
    pub(crate) tone: ToneMapParams,
    /// Which file the edit was made on. An edit kept for another file (the original was
    /// replaced since) is not applied.
    #[serde(default)]
    pub(crate) stamp: Option<EditStamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EditStamp {
    pub(crate) file_size_bytes: u64,
    pub(crate) duration_ms: u64,
}

/// What the window asks for. `edit: None` means the edit kept with the clip, or the whole
/// clip when there is none. `last_secs` counts from the end of the recording and leaves a
/// kept edit out; as long as the clip or longer, it means all of the recording.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum JobRequest {
    /// A version that fits Discord, on the clipboard. Nothing leaves the PC.
    CopyForDiscord {
        clip_ids: Vec<String>,
        /// Only the last seconds of each clip.
        #[serde(default)]
        last_secs: Option<u32>,
        #[serde(default)]
        edit: Option<ClipEdit>,
        /// `None`: the size in Settings.
        #[serde(default)]
        limit_mb: Option<u32>,
    },
    /// The same version, sent to a channel.
    PostToChannel {
        clip_ids: Vec<String>,
        #[serde(default)]
        last_secs: Option<u32>,
        #[serde(default)]
        edit: Option<ClipEdit>,
        #[serde(default)]
        limit_mb: Option<u32>,
        webhook_id: String,
        /// Exactly what is posted above the clip. The user sees it first.
        caption: String,
    },
    /// A file in the Exports folder.
    SaveFile {
        clip_id: String,
        #[serde(default)]
        edit: Option<ClipEdit>,
        output: OutputOptions,
        keep_hdr: bool,
    },
    /// A clip of its own in the Library.
    SaveAsClip {
        clip_id: String,
        #[serde(default)]
        edit: Option<ClipEdit>,
        keep_hdr: bool,
    },
    /// The edit becomes the recording.
    ReplaceOriginal {
        clip_id: String,
        edit: ClipEdit,
        keep_hdr: bool,
    },
    /// The same clip in a smaller file.
    Shrink {
        clip_ids: Vec<String>,
        strength: ShrinkStrength,
    },
    /// Two or more clips joined into a new clip in the Library, in the order given.
    StitchClips {
        clip_ids: Vec<String>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        allow_convert: bool,
        #[serde(default)]
        delete_originals: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum JobState {
    Waiting,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct JobResult {
    pub(crate) paths: Vec<String>,
    pub(crate) file_size_bytes: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) fps: u32,
    /// It is on the clipboard now.
    pub(crate) copied: bool,
    /// The posted message.
    pub(crate) link: Option<String>,
    /// The clip that was made or changed.
    pub(crate) clip: Option<ClipRecord>,
    /// What the user should know about it, in their words.
    pub(crate) notes: Vec<String>,
    /// For `stitch_clips` with `delete_originals`: how many originals were removed post-commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) deleted_originals: Option<u32>,
    /// For `stitch_clips` with `delete_originals`: how many originals could not be removed post-commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) failed_original_deletes: Option<u32>,
}

/// One job as the window shows it. Sent whole with every `job-changed` event.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct JobInfo {
    pub(crate) id: String,
    /// The `kind` of its request.
    pub(crate) kind: String,
    pub(crate) clip_ids: Vec<String>,
    /// Of a post: the channel it goes to.
    pub(crate) webhook_id: Option<String>,
    /// "Copy for Discord: Hades II, the last 15 s"
    pub(crate) title: String,
    pub(crate) state: JobState,
    /// What it is doing ("Making the copy", "Sending 4 of 18 MB").
    pub(crate) stage: String,
    /// 0 to 1; `None` while that is not known.
    pub(crate) progress: Option<f32>,
    pub(crate) result: Option<JobResult>,
    pub(crate) error: Option<String>,
    pub(crate) can_retry: bool,
    /// With `Failed`: it may have arrived all the same, and `error` says where to look.
    pub(crate) unsure: bool,
    pub(crate) created_ms: u64,
}

/// The jobs of this run of LumaClip. One runs at a time ([`queue`]).
#[derive(Default)]
pub(crate) struct Jobs(OnceLock<Office>);

/// What there is as soon as somebody has asked for a job.
struct Office {
    queue: Arc<Queue>,
    desk: Arc<Desk>,
}

impl Jobs {
    fn office(&self, app: &AppHandle) -> &Office {
        self.0.get_or_init(|| {
            let state = app.state::<StudioState>();
            let recorder = Arc::clone(&state.recorder);
            let program = Program { app: app.clone(), recorder: Arc::clone(&recorder) };
            let clips_in_use = recorder.clips_in_use.clone();
            let app = app.clone();
            let tell = move |job: &JobInfo| {
                let _ = app.emit("job-changed", job);
                if let Some((title, body)) = told_by_balloon(job, recorder.config.read().show_save_toast) {
                    if !window_is_in_front() {
                        tray::balloon(&title, &body);
                    }
                }
            };
            Office {
                queue: Queue::new(clips_in_use, tell),
                desk: Arc::new(Desk::new(state.paths.clone(), Arc::clone(&state.db), Box::new(program))),
            }
        })
    }

    pub(crate) fn all(&self) -> Vec<JobInfo> {
        self.0.get().map(|office| office.queue.all()).unwrap_or_default()
    }

    /// Waiting and running jobs, for the question that quitting asks.
    pub(crate) fn unfinished(&self) -> Vec<JobInfo> {
        self.0.get().map(|office| office.queue.unfinished()).unwrap_or_default()
    }

    pub(crate) fn cancel(&self, id: &str) -> Result<(), String> {
        self.0.get().map_or(Ok(()), |office| office.queue.cancel(id))
    }

    pub(crate) fn retry(&self, id: &str) -> Result<JobInfo, String> {
        let office = self.0.get().ok_or("This is not in the list any more.")?;
        office.queue.retry(id)
    }

    pub(crate) fn dismiss(&self, id: &str) -> Result<(), String> {
        self.0.get().map_or(Ok(()), |office| office.queue.dismiss(id))
    }

    /// Whether `file` was made by a job since LumaClip started.
    pub(crate) fn has_made(&self, file: &Path) -> bool {
        self.0.get().is_some_and(|office| office.desk.has_made(file))
    }

    /// Ends everything and removes half-written files. For quitting.
    pub(crate) fn stop_all(&self) {
        if let Some(office) = self.0.get() {
            office.queue.close();
        }
    }
}

/// At the start of LumaClip, in the background: puts right what was left when it was ended in
/// the middle of a job, and deletes the copies for Discord whose time is over.
pub(crate) fn clear_up_in_background(paths: &LumaClipPaths) {
    let paths = paths.clone();
    let _ = std::thread::Builder::new().name("lumaclip-clear-up".into()).spawn(move || {
        if let Err(e) = clear_up(&paths) {
            tracing::warn!("Could not clear up after jobs from before this start: {e}");
        }
    });
}

fn clear_up(paths: &LumaClipPaths) -> Result<(), String> {
    let config = load_config_for(paths)?;
    let db = ClipCatalog::open(&paths.db_file).map_err(|e| format!("{e:#}"))?;
    let clips = db.clip_files().map_err(|e| format!("{e:#}"))?;
    // Recordings are replaced where they are. Everything else is made in the folders that go
    // with a clips folder: the present one, or an earlier one that still has clips.
    let mut folders: HashSet<PathBuf> =
        clips.iter().filter_map(|(_, file)| file.parent().map(Path::to_path_buf)).collect();
    let present = [config.buffer.clips_dir, paths.default_clips_dir.clone()];
    for clips_folder in folders.clone().into_iter().chain(present) {
        let layout = resolve_storage_layout(&clips_folder);
        let copies = Copies::within(&layout.exports_dir);
        copies.remove_old(copies::now_ms());
        folders.extend([copies.folder().to_path_buf(), layout.clips_dir, layout.exports_dir]);
    }
    let size_in_catalogue = |file: &Path| {
        let (id, _) = clips.iter().find(|(_, clip)| clip.as_os_str().eq_ignore_ascii_case(file))?;
        Some(db.get_clip(id).ok()??.file_size_bytes)
    };
    files::clear_up(&folders, &size_in_catalogue);
    Ok(())
}

/// LumaClip's own window is in front, and tells the user itself.
fn window_is_in_front() -> bool {
    let mut process = 0;
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process));
        process == GetCurrentProcessId()
    }
}

/// Puts a job in the queue; it runs without the window from here on.
pub(crate) fn start(app: &AppHandle, request: JobRequest) -> Result<JobInfo, String> {
    let state = app.state::<StudioState>();
    let office = state.jobs.office(app);
    office.queue.add(new_job(&office.desk, request)?)
}

/// "Copy the last 30 seconds for Discord" in the tray menu: the newest clip. The outcome
/// is told by a balloon, because no window may be open.
pub(crate) fn copy_end_of_newest_clip(app: &AppHandle, last_secs: u32) -> Result<JobInfo, String> {
    let state = app.state::<StudioState>();
    // The same one that the menu names.
    let query = ClipQuery { limit: Some(1), ..Default::default() };
    let newest = state.jobs.office(app).desk.catalogue(|db| db.list_clips(&query))?;
    let clip_ids: Vec<String> = newest.into_iter().map(|clip| clip.id).collect();
    if clip_ids.is_empty() {
        return Err("There is no clip in the Library yet.".into());
    }
    start(app, JobRequest::CopyForDiscord { clip_ids, last_secs: Some(last_secs), edit: None, limit_mb: None })
}

/// As many characters as Discord takes above a clip.
const LONGEST_CAPTION: usize = 2000;

/// Looks up what a request is about. What can be told at once that it does not work is an
/// error here, and no job.
fn new_job(desk: &Arc<Desk>, request: JobRequest) -> Result<NewJob, String> {
    use JobRequest::*;
    let (ids, edit, last_secs): (&[String], _, _) = match &request {
        CopyForDiscord { clip_ids, last_secs, edit, .. } | PostToChannel { clip_ids, last_secs, edit, .. } => {
            (clip_ids, edit.as_ref(), *last_secs)
        }
        SaveFile { clip_id, edit, .. } | SaveAsClip { clip_id, edit, .. } => {
            (std::slice::from_ref(clip_id), edit.as_ref(), None)
        }
        ReplaceOriginal { clip_id, edit, .. } => (std::slice::from_ref(clip_id), Some(edit), None),
        Shrink { clip_ids, .. } | StitchClips { clip_ids, .. } => (clip_ids, None, None),
    };
    let (mut asked, mut clips): (Vec<Asked>, Vec<ClipRecord>) = Default::default();
    for id in ids {
        // The same clip twice is not two clips.
        if asked.iter().all(|asked| asked.id != *id) {
            let (one, clip) = desk.ask_for(id, edit, last_secs)?;
            asked.push(one);
            clips.push(clip);
        }
    }
    let clip_ids: Vec<String> = asked.iter().map(|asked| asked.id.clone()).collect();
    let first = asked.first().cloned().ok_or("No clip is chosen.")?;
    if matches!(request, StitchClips { .. }) && asked.len() < 2 {
        return Err("Select at least 2 clips to stitch together.".into());
    }
    // With several clips the others go on, and this one is told about at the end.
    if let (1, Err(why), false) = (asked.len(), &first.part, matches!(request, Shrink { .. })) {
        return Err(why.clone());
    }

    let upload = desk.outside.config().upload;
    let channel = match &request {
        PostToChannel { webhook_id, caption, .. } => {
            if caption.chars().count() > LONGEST_CAPTION {
                return Err(format!("The text is too long. Discord takes {LONGEST_CAPTION} characters."));
            }
            let channel = upload.discord_webhooks.iter().find(|channel| channel.id == *webhook_id);
            let channel = channel.ok_or("This channel is no longer in Settings.")?;
            Some(format!("#{}", channel.name.trim_start_matches('#')))
        }
        _ => None,
    };
    let title = part::title_of(&request, &clips, channel.as_deref());
    let as_json = serde_json::to_value(&request).map_err(|e| e.to_string())?;
    let kind = as_json["kind"].as_str().unwrap_or_default().to_string();
    let webhook_id = as_json["webhook_id"].as_str().map(str::to_string);
    // What is kept with a clip and what is chosen in Settings can have changed since the same
    // was asked for. Stitching ignores saved edits and Discord size limits.
    let parts: Vec<Option<&ClipEdit>> = asked.iter().map(|asked| asked.part.as_ref().ok()).collect();
    let as_text = match &request {
        StitchClips { .. } => as_json.to_string(),
        _ => serde_json::json!([as_json, parts, upload.default_discord_limit_mb]).to_string(),
    };

    let desk = Arc::clone(desk);
    let limit = |limit_mb: Option<u32>| limit_mb.unwrap_or(upload.default_discord_limit_mb);
    let work: Box<dyn Work> = match request {
        CopyForDiscord { limit_mb, .. } => Box::new(sending::CopyForDiscord::new(desk, asked, limit(limit_mb))),
        PostToChannel { limit_mb, webhook_id, caption, .. } => {
            let channel = sending::Channel { id: webhook_id, name: channel.unwrap_or_default() };
            Box::new(sending::PostToChannel::new(desk, asked, limit(limit_mb), channel, caption))
        }
        SaveFile { output, keep_hdr, .. } => Box::new(saving::SaveFile { desk, clip: first, output, keep_hdr }),
        SaveAsClip { keep_hdr, .. } => Box::new(saving::SaveAsClip { desk, clip: first, keep_hdr }),
        ReplaceOriginal { .. } => Box::new(saving::ReplaceOriginal { desk, clip: first }),
        Shrink { strength, .. } => Box::new(saving::Shrink { desk, clip_ids: clip_ids.clone(), strength }),
        StitchClips { title: custom_title, allow_convert, delete_originals, .. } => {
            Box::new(saving::StitchClips {
                desk,
                clip_ids: clip_ids.clone(),
                title: custom_title,
                allow_convert,
                delete_originals,
            })
        }
    };
    Ok(NewJob { kind, clip_ids, webhook_id, title, request: as_text, work })
}

/// What a balloon at the tray icon says about a job that is over, for when LumaClip's window
/// is not in front. `good_news`: the user wants to hear when something has worked (the same
/// setting as for a saved clip). That a copy waits on the clipboard is always worth it.
fn told_by_balloon(job: &JobInfo, good_news: bool) -> Option<(String, String)> {
    let result = job.result.as_ref();
    let is_several = result.is_some_and(|result| result.paths.len() > 1);
    let title = match (job.state, job.kind.as_str()) {
        (JobState::Failed, "copy_for_discord") => "The copy was not made",
        (JobState::Failed, "post_to_channel") if job.unsure => "Not sure that it arrived",
        (JobState::Failed, "post_to_channel") => "It was not posted",
        (JobState::Failed, "save_file") => "The file was not made",
        (JobState::Failed, "save_as_clip") => "The clip was not made",
        (JobState::Failed, "stitch_clips") => "The clips were not stitched",
        (JobState::Failed, _) => "The recording is unchanged",
        (JobState::Done, "copy_for_discord") if result.is_some_and(|result| result.copied) => {
            "Copied. Press Ctrl+V in Discord"
        }
        (JobState::Done, "copy_for_discord") if is_several => "The copies are ready",
        (JobState::Done, "copy_for_discord") => "The copy is ready",
        (JobState::Done, _) if !good_news => return None,
        (JobState::Done, "post_to_channel") => "Posted",
        (JobState::Done, "save_file") => "The file is ready",
        (JobState::Done, "save_as_clip") => "The new clip is in the Library",
        (JobState::Done, "stitch_clips") => "The stitched clip is in the Library",
        (JobState::Done, "replace_original") => "The recording is now the edited version",
        (JobState::Done, _) => "Done",
        _ => return None,
    };
    // A balloon has little room, and what is new comes first.
    let mut news: Vec<&str> = job.error.as_deref().into_iter().collect();
    news.extend(result.iter().flat_map(|result| result.notes.iter().map(String::as_str)));
    if job.kind == "copy_for_discord" && result.is_some_and(|result| !result.copied) {
        // After the reason: there it can be copied by hand.
        let to_do = if is_several { "Open LumaClip to copy them." } else { "Open LumaClip to copy it." };
        news.insert(news.len().min(1), to_do);
    }
    let body = [news.join(" "), job.title.clone()].into_iter().filter(|line| !line.is_empty()).collect::<Vec<_>>();
    Some((title.into(), body.join("\n")))
}
