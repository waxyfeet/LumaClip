//! The recorder. One thread captures and encodes (`recorder_loop`); saves, recoveries and
//! screenshots run on threads of their own; the rest of the program talks to it through
//! [`RecorderHandle`].
//!
//! Every module here starts with `use super::*`, so the imports below are shared by all.

mod camera;
mod events;
mod footage;
mod handle;
mod lookout;
mod notes;
mod proof;
mod recorder_loop;
mod recovery;
mod saves;
mod second_look;
mod session;
mod shots;
mod sound;
mod spill;
mod trouble;

pub use events::{DaemonUiEvent, SavedReplayInfo};
pub use handle::{PipelineCommand, RecorderDetails, RecorderHandle};
pub use camera::select_effective_codec;
pub use recovery::{list_unsaved_recordings, UnsavedRecordings, UnsavedRetryOutcome};
pub(crate) use saves::{ensure_output_folder, sanitize_clip_stem, NotListed};

use camera::*;
use events::*;
use footage::*;
use lookout::*;
use recorder_loop::*;
use recovery::*;
use saves::*;
use second_look::*;
use session::*;
use shots::*;
use sound::*;
use spill::*;
use trouble::*;

use crate::game_detect::{
    current_process_ram_mb, find_active_game_window, add_to_ignore_list, is_user_forced_exe,
    is_user_ignored_exe, resolve_game_name, GameLists, UNKNOWN_EXE_NAME,
};
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use lumaclip_audio::{AudioCaptureManager, EncodedAudioPacket, LaneStatus};
use lumaclip_buffer::{
    drive_name, free_space_bytes, mux_gop_reader_to_mp4, mux_replay_to_mp4,
    why_not_written, FinishedSpill, GopChunk, GopSpillIter, ReplayOrder, ReplaySnapshot,
    RingSnapshotter, SpillReadFailure, SpillWriter, StoredAudioPacket, StoredVideoPacket,
};
#[cfg(test)]
use lumaclip_buffer::open_split;
use crate::game_detect::{still_looks_like_a_game, GameQualifier};
use lumaclip_capture::{
    qpc_now_us, CfrFramePacer, ColorConvertPipeline, DxgiOutputCapturer, GpuDeviceContext,
    WgcWindowCapturer,
};
use lumaclip_core::{
    AppConfig, CaptureMode, ClipCatalog, ClipRecord, ColorSpaceEpoch, DaemonTelemetry,
    HdrLightStats, HighlightMarker, LumaClipPaths, MarkerKind, RecorderState, ResolutionPreset,
    RingStorageMode, SaveInProgress, SaveKind, SessionGap, TidyReceipt,
};
use crate::health::{judge, Vitals};
use crate::thumbnails::ThumbnailQueue;
use lumaclip_core::ClipsInUse;
use lumaclip_encode::{NvencEncoder, NvencSessionConfig, DEFAULT_GOP_SECS};
use crate::screenshot::{save_screenshot, ScreenshotMeta};
use lumaclip_capture::PendingFrameGrab;
use parking_lot::{Mutex, RwLock};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender as UiSender;
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use uuid::Uuid;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};

/// What the recorder knows about the footage that it hands over for a save.
#[derive(Clone, Debug, Default)]
struct Footage {
    game_name: String,
    game_exe: String,
    /// What was not recorded in this time, and why, in the user's words.
    gaps: Vec<SessionGap>,
    /// Sound tracks that had no source, as they can stand after "without": "your voice".
    silent: Vec<String>,
    /// Since when it was being recorded.
    began: Option<DateTime<Utc>>,
    /// Taken on the page of the first start, to see that it works.
    trial: bool,
    /// Of a recording: known as soon as its save is over.
    outcome: Arc<OnceLock<Outcome>>,
}

/// What became of a recording after it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Saved,
    /// Some of it at least waits in its file for another try.
    NotYet,
    /// There was no footage in it.
    Nothing,
}

#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod save_tests;
#[cfg(test)]
mod tests;
