//! Work that goes on after the click: copies for Discord, posts, files, shrinking.
//!
//! A job belongs to the program, not to the window: it finishes when the window is closed,
//! a second one waits for the first instead of cancelling it, and a failed one can be
//! tried again. The list is kept in memory only; what is unfinished when LumaClip quits is
//! gone, which is why quitting asks first ([`Jobs::unfinished`]).

use crate::*;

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
}

/// One job as the window shows it. Sent whole with every `job-changed` event.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct JobInfo {
    pub(crate) id: String,
    /// The `kind` of its request.
    pub(crate) kind: String,
    pub(crate) clip_ids: Vec<String>,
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
    pub(crate) created_ms: u64,
}

/// The queue. One job runs at a time.
#[derive(Default)]
pub(crate) struct Jobs {}

impl Jobs {
    /// Waiting and running jobs, for the question that quitting asks.
    pub(crate) fn unfinished(&self) -> Vec<JobInfo> {
        Vec::new()
    }

    /// Ends everything and removes half-written files. For quitting.
    pub(crate) fn stop_all(&self) {}
}

/// Puts a job in the queue; it runs without the window from here on.
pub(crate) fn start(_app: &AppHandle, _request: JobRequest) -> Result<JobInfo, String> {
    Err(NOT_BUILT.into())
}

/// "Copy the last 30 seconds for Discord" in the tray menu: the newest clip. The outcome
/// is told by a balloon, because no window may be open.
pub(crate) fn copy_end_of_newest_clip(_app: &AppHandle, _last_secs: u32) -> Result<JobInfo, String> {
    Err(NOT_BUILT.into())
}

/// What a command answers until its part is built.
pub(crate) const NOT_BUILT: &str = "This is not available yet";
