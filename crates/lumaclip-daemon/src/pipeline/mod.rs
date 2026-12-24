//! The recorder. One thread captures and encodes (`recorder_loop`); saves, recoveries and
//! screenshots run on threads of their own; the rest of the program talks to it through
//! [`RecorderHandle`].
//!
//! Every module here starts with `use super::*`, so the imports below are shared by all.

#[allow(dead_code)] // the loop still has all of it itself
mod camera;
mod events;
#[allow(dead_code)] // the loop still writes the replay by itself
mod footage;
mod handle;
#[allow(dead_code)] // the loop still looks for games by itself
mod lookout;
mod recorder_loop;
mod recovery;
mod saves;
#[allow(dead_code)] // the loop still has all of it itself
mod session;
mod shots;
#[allow(dead_code)] // the loop still opens the tracks by itself
mod sound;
#[allow(dead_code)] // the loop still has all of it itself
mod trouble;

pub use events::{DaemonUiEvent, SavedReplayInfo};
pub use handle::{PipelineCommand, RecorderDetails, RecorderHandle};
pub use camera::select_effective_codec;
pub use recovery::{list_unsaved_recordings, UnsavedRecordings, UnsavedRetryOutcome};
pub(crate) use saves::{ensure_output_folder, sanitize_clip_stem};

use camera::*;
use events::*;
use footage::*;
#[cfg(test)]
use handle::*;
use recorder_loop::*;
use recovery::*;
use saves::*;
use shots::*;

use crate::game_detect::{
    current_process_ram_mb, find_active_game_window, is_privacy_blocked_window,
    add_to_ignore_list, is_user_forced_exe, is_user_ignored_exe, is_window_still_alive,
    resolve_game_name, GameLists, UNKNOWN_EXE_NAME,
};
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use lumaclip_audio::{AudioCaptureManager, EncodedAudioPacket, LaneStatus};
use lumaclip_buffer::{
    drive_name, free_space_bytes, mux_gop_reader_to_mp4, mux_replay_to_mp4, open_split,
    scan_spill_gops, why_not_written, FinishedSpill, GopChunk, GopSpillIter, ReplayOrder,
    ReplaySnapshot, RingSnapshotter, RingWriter, SpillReadFailure, SpillScan, SpillWriter,
    StoredAudioPacket, StoredVideoPacket,
};
use crate::game_detect::{still_looks_like_a_game, GameQualifier};
use lumaclip_capture::{
    qpc_now_us, CfrFramePacer, ColorConvertPipeline, DxgiOutputCapturer, GpuDeviceContext,
    WgcWindowCapturer,
};
use lumaclip_core::{
    AppConfig, CaptureMode, ClipCatalog, ClipRecord, ColorSpaceEpoch, DaemonTelemetry,
    HdrLightStats, HighlightMarker, LumaClipPaths, MarkerKind, RecorderHealth, RecorderState,
    ResolutionPreset,
    RingStorageMode, SaveInProgress, SaveKind, SessionGap, TidyReceipt,
};
use crate::health::{judge, Vitals};
use crate::thumbnails::ThumbnailQueue;
use lumaclip_core::ClipsInUse;
use lumaclip_encode::{NvencEncoder, NvencSessionConfig, DEFAULT_GOP_SECS};
use crate::screenshot::{make_screenshot_thumbnail, save_screenshot, ScreenshotMeta};
use lumaclip_capture::PendingFrameGrab;
use lumaclip_export::generate_tonemapped_thumbnail;
use parking_lot::{Mutex, RwLock};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender as UiSender;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use uuid::Uuid;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
};

/// What the recorder knows about the footage that it hands over for a save.
#[derive(Clone, Debug, Default)]
#[expect(dead_code, reason = "the recorder's loop and the saves are being written against it")]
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
}

#[cfg(test)]
mod save_tests;
#[cfg(test)]
mod tests;
