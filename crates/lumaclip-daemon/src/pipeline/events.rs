//! What the recorder tells the interface, and the ticket that says a save is under way.

use super::*;
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub struct SavedReplayInfo {
    pub clip_id: String,
    pub file_path: String,
    pub game_name: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone)]
pub enum DaemonUiEvent {
    ReloadHotkeys,
    /// Release (`true`) or re-register (`false`) the global hotkeys; see
    /// [`RecorderHandle::set_hotkeys_suspended`].
    HotkeysSuspended {
        suspended: bool,
    },
    ReplaySaved {
        clip_id: String,
        file_path: String,
        game_name: String,
        duration_ms: u64,
        /// What the user should know about this clip, in their words: "without your
        /// voice", "0:20 of 2:00: the recording had only just started". Empty: it is what
        /// was asked for.
        notes: Vec<String>,
        /// It is of the test at the first start, and only shows the desktop.
        trial: bool,
    },
    /// A save was asked for and there was nothing to save (nothing buffered, Instant
    /// Replay off). Not an error: `message` says why, and the "no" sound is played.
    NothingToSave {
        message: String,
    },
    /// The storage rule removed clips after a save.
    LibraryTidied {
        receipt: TidyReceipt,
    },
    ThumbnailReady {
        clip_id: String,
        thumbnail_path: String,
    },
    /// A screenshot asked for by hotkey or tray menu was saved.
    ScreenshotSaved {
        screenshot_id: String,
        file_path: String,
        game_name: String,
        is_hdr: bool,
    },
    MarkerDropped {
        label: String,
    },
    ManualRecordToggled {
        recording: bool,
    },
    ReplayToggled {
        enabled: bool,
    },
    StatusChanged,
    PipelineError {
        message: String,
    },
    /// A save has been accepted and is under way: the first sign that the key or button
    /// did something, sent before any footage is read. Always followed by exactly one
    /// `SaveEnded` with the same id.
    SaveStarted {
        save_id: String,
        kind: SaveKind,
        game_name: String,
    },
    /// The save `save_id` is over. `clip_id` is the clip it made (the first one, when a
    /// recording was saved in parts); `None` when it made none. Sent before the
    /// `ReplaySaved` or `PipelineError` that says how it went, where there is one.
    SaveEnded {
        save_id: String,
        clip_id: Option<String>,
    },
    /// The library was tidied after a save had already been reported (by `ReplaySaved`, or
    /// by the answer to the Save Replay button): `removed` entries went, old clips deleted
    /// to stay under the storage cap and entries whose file is gone. 0 when the tidying
    /// stopped half-way, so that the number is not known, and when nothing went but older
    /// clips got another name for their game.
    LibraryChanged {
        removed: usize,
    },
}

#[derive(Clone, Default)]
pub(super) struct UiNotifier {
    pub(super) tx: Option<UiSender<DaemonUiEvent>>,
    /// The saves under way, oldest first. Shared by every copy of this notifier, and
    /// read into the telemetry for a window that was not listening when one started.
    pub(super) saving: Arc<Mutex<Vec<SaveInProgress>>>,
    /// What a save works with besides telling about itself. They come along here because
    /// they go to the same places.
    pub(super) clips_in_use: ClipsInUse,
    pub(super) thumbnails: ThumbnailQueue,
    pub(super) waiting: WaitingRecordings,
    pub(super) closing: Closing,
}

/// Since when LumaClip is closing. From then on nobody finishes what the next start can go on
/// with. Shared by every copy.
#[derive(Clone, Default)]
pub(super) struct Closing(Arc<OnceLock<Instant>>);

impl Closing {
    pub(super) fn begin(&self) {
        self.0.get_or_init(Instant::now);
    }

    pub(super) fn has_begun(&self) -> bool {
        self.has_lasted(Duration::ZERO)
    }

    pub(super) fn has_lasted(&self, at_least: Duration) -> bool {
        self.0.get().is_some_and(|since| since.elapsed() >= at_least)
    }

    #[cfg(test)]
    pub(super) fn since(began: Instant) -> Self {
        Self(Arc::new(OnceLock::from(began)))
    }
}

impl UiNotifier {
    pub(super) fn new(tx: Option<UiSender<DaemonUiEvent>>) -> Self {
        Self {
            tx,
            ..Default::default()
        }
    }

    pub(super) fn notify(&self, ev: DaemonUiEvent) {
        if let Some(ref tx) = self.tx {
            let _ = tx.send(ev);
        }
    }

    /// Says that a save is under way and gives the ticket that says when it is over.
    pub(super) fn begin_save(&self, kind: SaveKind, game_name: &str) -> SaveTicket {
        let accepted = Instant::now();
        let save_id = Uuid::new_v4().to_string();
        self.saving.lock().push(SaveInProgress {
            save_id: save_id.clone(),
            kind,
            game_name: game_name.to_string(),
        });
        self.notify(DaemonUiEvent::SaveStarted {
            save_id: save_id.clone(),
            kind,
            game_name: game_name.to_string(),
        });
        SaveTicket {
            save_id,
            clip_id: None,
            notifier: self.clone(),
            accepted,
        }
    }

    pub(super) fn saves_in_progress(&self) -> Vec<SaveInProgress> {
        self.saving.lock().clone()
    }
}

/// One save, from the moment it is accepted until it is over. Making one tells the
/// interface that a save is under way; letting go of it tells it the save is over, however
/// that comes about: the save worked, failed or crashed, or its thread could not be
/// started. So the recorder never leaves a save listed as under way. (What the window
/// makes of the two messages is its own business: `utils/pendingSaves.ts`.)
pub(super) struct SaveTicket {
    pub(super) save_id: String,
    pub(super) clip_id: Option<String>,
    pub(super) notifier: UiNotifier,
    /// When the save was accepted: where the time in the log is counted from.
    pub(super) accepted: Instant,
}

impl SaveTicket {
    /// The save made the clip `clip_id`, and is over.
    pub(super) fn saved(mut self, clip_id: &str) {
        self.clip_id = Some(clip_id.to_string());
    }
}

impl Drop for SaveTicket {
    fn drop(&mut self) {
        // The message first, the list second. A status read in between still lists the
        // save: a window that has not had the message yet keeps showing the save until
        // it comes, and one that has had it remembers that the save is over. The other
        // way round, such a status says "no save under way" before the message has said
        // which clip the save made. (A status read after both can still reach the window
        // ahead of the message. The window copes with that as well: see `saveEnded` in
        // `utils/pendingSaves.ts`.)
        self.notifier.notify(DaemonUiEvent::SaveEnded {
            save_id: self.save_id.clone(),
            clip_id: self.clip_id.take(),
        });
        self.notifier
            .saving
            .lock()
            .retain(|s| s.save_id != self.save_id);
    }
}
