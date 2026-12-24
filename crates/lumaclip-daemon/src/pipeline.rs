use crate::game_detect::{
    current_process_ram_mb, find_active_game_window, is_privacy_blocked_window,
    add_to_ignore_list, is_user_forced_exe, is_user_ignored_exe, is_window_still_alive,
    resolve_game_name, GameLists, UNKNOWN_EXE_NAME,
};
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use crossbeam_channel::{bounded, Receiver, Sender};
use lumaclip_audio::{AudioCaptureManager, EncodedAudioPacket};
use lumaclip_buffer::{
    free_space_bytes, mux_gop_reader_to_mp4, open_split, scan_spill_gops, GopChunk, GopSpillFile,
    GopSpillIter, RingSnapshotter, RingWriter, SpillReadFailure, SpillScan, StoredAudioPacket,
    StoredVideoPacket,
};
use crate::game_detect::{desktop_ui_framework_now, GameQualifier};
use lumaclip_capture::{
    qpc_now_us, CfrFramePacer, ColorConvertPipeline, DxgiOutputCapturer, GpuDeviceContext,
    WgcWindowCapturer,
};
use lumaclip_core::{
    AppConfig, CaptureMode, ClipCatalog, ClipRecord, ColorSpaceEpoch, DaemonTelemetry,
    HdrLightStats, HighlightMarker, LumaClipPaths, MarkerKind, RecorderState, ResolutionPreset,
    RingStorageMode, SaveInProgress, SaveKind,
};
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
    ScreenshotThumbnailReady {
        screenshot_id: String,
        thumbnail_path: String,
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
    /// stopped half-way, so that the number is not known.
    LibraryChanged {
        removed: usize,
    },
}

#[derive(Clone, Default)]
struct UiNotifier {
    tx: Option<UiSender<DaemonUiEvent>>,
    /// The saves under way, oldest first. Shared by every copy of this notifier, and
    /// read into the telemetry for a window that was not listening when one started.
    saving: Arc<Mutex<Vec<SaveInProgress>>>,
}

impl UiNotifier {
    fn new(tx: Option<UiSender<DaemonUiEvent>>) -> Self {
        Self {
            tx,
            saving: Arc::default(),
        }
    }

    fn notify(&self, ev: DaemonUiEvent) {
        if let Some(ref tx) = self.tx {
            let _ = tx.send(ev);
        }
    }

    /// Says that a save is under way and gives the ticket that says when it is over.
    fn begin_save(&self, kind: SaveKind, game_name: &str) -> SaveTicket {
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

    fn saves_in_progress(&self) -> Vec<SaveInProgress> {
        self.saving.lock().clone()
    }
}

/// One save, from the moment it is accepted until it is over. Making one tells the
/// interface that a save is under way; letting go of it tells it the save is over, however
/// that comes about: the save worked, failed or crashed, or its thread could not be
/// started. So the recorder never leaves a save listed as under way. (What the window
/// makes of the two messages is its own business: `utils/pendingSaves.ts`.)
struct SaveTicket {
    save_id: String,
    clip_id: Option<String>,
    notifier: UiNotifier,
    /// When the save was accepted: where the time in the log is counted from.
    accepted: Instant,
}

impl SaveTicket {
    /// The save made the clip `clip_id`, and is over.
    fn saved(mut self, clip_id: &str) {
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

pub enum PipelineCommand {
    SaveReplay {
        duration_secs: Option<u32>,
        reply: Option<Sender<Result<(String, PathBuf)>>>,
    },
    CaptureTestClip {
        secs: u32,
        reply: Sender<Result<(String, PathBuf)>>,
    },
    DropMarker {
        label: Option<String>,
    },
    /// Save a picture of the next captured frame. Without `reply` (hotkey, tray) the
    /// outcome is reported as a UI event instead.
    TakeScreenshot {
        reply: Option<Sender<Result<(String, PathBuf)>>>,
    },
    SetPaused(bool),
    ToggleManualRecord,
    UpdateConfig(Box<AppConfig>),
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CapturePixelFormat {
    Dxgi(i32),
    Wgc(i32),
}

enum ActiveCapturer {
    Wgc {
        cap: WgcWindowCapturer,
        hwnd_raw: isize,
    },
    Dxgi(DxgiOutputCapturer),
}

impl ActiveCapturer {
    fn color_epoch(&self) -> ColorSpaceEpoch {
        match self {
            Self::Wgc { cap, .. } => cap.color_epoch(),
            Self::Dxgi(cap) => cap.color_epoch(),
        }
    }

    fn pixel_format(&self) -> CapturePixelFormat {
        match self {
            Self::Wgc { cap, .. } => CapturePixelFormat::Wgc(cap.pixel_format().0),
            Self::Dxgi(cap) => CapturePixelFormat::Dxgi(cap.pixel_format().0),
        }
    }

    fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Wgc { cap, .. } => cap.dimensions(),
            Self::Dxgi(cap) => cap.dimensions(),
        }
    }

    fn mode(&self) -> CaptureMode {
        match self {
            Self::Wgc { .. } => CaptureMode::WgcGameWindow,
            Self::Dxgi(_) => CaptureMode::DxgiMonitor,
        }
    }

    fn acquire_latest_texture(
        &mut self,
    ) -> Result<Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>> {
        match self {
            Self::Wgc { cap, .. } => cap.acquire_latest_texture(),
            Self::Dxgi(cap) => cap.acquire_latest_texture(),
        }
    }

    /// A number for the picture the last `acquire_latest_texture` handed out: the same
    /// while the game (or the desktop) has shown nothing new, another one as soon as it
    /// has, and never one that another capturer has used.
    fn frame_serial(&self) -> u64 {
        match self {
            Self::Wgc { cap, .. } => cap.frame_serial(),
            Self::Dxgi(cap) => cap.frame_serial(),
        }
    }

    /// The recording's frame rate changed. Game-window capture asks Windows for frames at
    /// about that rate; Full Monitor capture takes what is there on every tick.
    fn set_target_fps(&mut self, fps: u32) {
        if let Self::Wgc { cap, .. } = self {
            cap.set_target_fps(fps);
        }
    }
}

#[derive(Clone)]
struct StickyGame {
    hwnd_raw: isize,
    name: String,
}

struct PipelineRuntime {
    cmd_tx: Sender<PipelineCommand>,
    stop_flag: Arc<AtomicBool>,
    worker: JoinHandle<()>,
}

pub struct RecorderHandle {
    paths: LumaClipPaths,
    pub telemetry: Arc<RwLock<DaemonTelemetry>>,
    pub config: Arc<RwLock<AppConfig>>,
    ui_notifier: UiNotifier,
    runtime: Mutex<Option<PipelineRuntime>>,
    lifecycle_lock: Mutex<()>,
    hotkey_suspend_gen: Arc<AtomicU64>,
}

impl RecorderHandle {
    pub fn start(
        paths: LumaClipPaths,
        config: AppConfig,
        ui_tx: Option<UiSender<DaemonUiEvent>>,
    ) -> Result<Self> {
        let initial_enabled = config.replay_enabled;
        let mut initial_tel = DaemonTelemetry {
            state: if initial_enabled {
                RecorderState::Idle
            } else {
                RecorderState::Off
            },
            fps: config.video.fps,
            codec: config.video.codec,
            capture_mode: config.video.capture_mode,
            replay_enabled: initial_enabled,
            daemon_ram_mb: current_process_ram_mb(),
            audio_peak_db: -96.0,
            ..Default::default()
        };
        if !initial_enabled {
            initial_tel.width = 0;
            initial_tel.height = 0;
            initial_tel.buffered_secs = 0;
        }

        let handle = Self {
            paths,
            telemetry: Arc::new(RwLock::new(initial_tel)),
            config: Arc::new(RwLock::new(config)),
            ui_notifier: UiNotifier::new(ui_tx),
            runtime: Mutex::new(None),
            lifecycle_lock: Mutex::new(()),
            hotkey_suspend_gen: Arc::new(AtomicU64::new(0)),
        };

        if initial_enabled {
            let _guard = handle.lifecycle_lock.lock();
            handle.spawn_pipeline_locked()?;
        }

        Ok(handle)
    }

    fn spawn_pipeline_locked(&self) -> Result<()> {
        {
            let mut rt = self.runtime.lock();
            if !reap_dead_pipeline(&mut rt) && rt.is_some() {
                return Ok(());
            }
        }

        let (cmd_tx, cmd_rx) = bounded(64);
        let stop_flag = Arc::new(AtomicBool::new(false));

        let paths_c = self.paths.clone();
        let tel_c = Arc::clone(&self.telemetry);
        let cfg_c = Arc::clone(&self.config);
        let stop_c = Arc::clone(&stop_flag);
        let ui_c = self.ui_notifier.clone();

        {
            let cfg = cfg_c.read();
            let mut tel = tel_c.write();
            tel.state = RecorderState::Idle;
            tel.replay_enabled = true;
            tel.fps = cfg.video.fps;
            tel.codec = cfg.video.codec;
            tel.capture_mode = cfg.video.capture_mode;
        }

        let worker = thread::Builder::new()
            .name("lumaclip-capture-pipeline".into())
            .spawn(move || {
                let tel_run = tel_c.clone();
                let ui_run = ui_c.clone();
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    run_pipeline_thread(paths_c, cfg_c, tel_run, cmd_rx, stop_c, ui_run)
                }));
                let failure = match outcome {
                    Ok(Ok(())) => None,
                    Ok(Err(e)) => Some(format!("{e:#}")),
                    Err(_) => Some("the capture pipeline crashed unexpectedly".to_string()),
                };
                if let Some(msg) = failure {
                    // Without this the status bar kept showing a healthy, armed recorder while
                    // nothing was being captured and every hotkey was silently dropped.
                    tracing::error!("Capture pipeline terminated with error: {msg}");
                    mark_pipeline_dead(&tel_c);
                    ui_c.notify(DaemonUiEvent::PipelineError {
                        message: format!(
                            "Recording stopped: {msg}. Turn Instant Replay off and on again to restart it."
                        ),
                    });
                    ui_c.notify(DaemonUiEvent::StatusChanged);
                }
            })
            .context("Failed to spawn capture pipeline thread")?;

        *self.runtime.lock() = Some(PipelineRuntime {
            cmd_tx,
            stop_flag,
            worker,
        });

        Ok(())
    }

    /// Sender for the running pipeline thread, or `None` when Instant Replay is off or the
    /// pipeline thread has died (which is reaped here so it can be restarted).
    fn live_cmd_tx(&self) -> Option<Sender<PipelineCommand>> {
        let mut rt = self.runtime.lock();
        reap_dead_pipeline(&mut rt);
        rt.as_ref().map(|r| r.cmd_tx.clone())
    }

    fn stop_pipeline_locked(&self) {
        let rt = self.runtime.lock().take();
        if let Some(rt) = rt {
            rt.stop_flag.store(true, Ordering::Relaxed);
            let _ = rt.cmd_tx.send(PipelineCommand::Shutdown);
            let _ = rt.worker.join();
        }
    }

    /// Toggles Instant Replay ON / OFF cleanly.
    /// When `false`, stops & joins capture, NVENC, WASAPI, and ring-I/O threads (0% GPU/CPU/disk).
    /// When `true`, starts the pipeline immediately (even mid-game).
    pub fn set_replay_enabled(&self, enabled: bool) -> Result<()> {
        self.set_replay_enabled_inner(enabled, true)
    }

    /// `persist = false` switches the recorder for this run only (the test clip), leaving
    /// the user's saved choice untouched on disk.
    fn set_replay_enabled_inner(&self, enabled: bool, persist: bool) -> Result<()> {
        let _guard = self.lifecycle_lock.lock();
        {
            let mut cfg = self.config.write();
            cfg.replay_enabled = enabled;
            if persist {
                if let Err(e) = cfg.save(&self.paths.config_file) {
                    tracing::warn!("Failed to persist replay_enabled={enabled}: {e:#}");
                }
            }
        }

        if enabled {
            self.spawn_pipeline_locked()?;
        } else {
            self.stop_pipeline_locked();
            let cfg = self.config.read();
            let warnings = self.telemetry.read().hotkey_warnings.clone();
            let mut tel = self.telemetry.write();
            *tel = DaemonTelemetry {
                state: RecorderState::Off,
                capture_mode: cfg.video.capture_mode,
                fps: cfg.video.fps,
                codec: cfg.video.codec,
                replay_enabled: false,
                hotkey_warnings: warnings,
                daemon_ram_mb: current_process_ram_mb(),
                audio_peak_db: -96.0,
                ..Default::default()
            };
        }

        self.ui_notifier
            .notify(DaemonUiEvent::ReplayToggled { enabled });
        Ok(())
    }

    pub fn save_replay_blocking(&self, duration_secs: Option<u32>) -> Result<(String, String)> {
        let cmd_tx = self
            .live_cmd_tx()
            .ok_or_else(|| anyhow!("Instant Replay is currently OFF"))?;

        let (tx, rx) = bounded(1);
        cmd_tx
            .send(PipelineCommand::SaveReplay {
                duration_secs,
                reply: Some(tx),
            })
            .context("Pipeline thread is not running")?;
        let (clip_id, path) = rx.recv().context("Pipeline dropped save reply")??;
        Ok((clip_id, path.to_string_lossy().into_owned()))
    }

    pub fn capture_test_clip_blocking(&self, secs: u32) -> Result<(String, String)> {
        // A test clip needs the pipeline running, but it must not permanently turn Instant
        // Replay on for a user who left it off: switch it on for this run only (nothing is
        // written to the config file) and switch it back afterwards.
        let was_enabled = self.config.read().replay_enabled;
        if !self.telemetry_snapshot().replay_enabled || self.live_cmd_tx().is_none() {
            self.set_replay_enabled_inner(true, was_enabled)?;
        }
        let result = (|| {
            let cmd_tx = self
                .live_cmd_tx()
                .ok_or_else(|| anyhow!("Instant Replay is currently OFF"))?;

            let (tx, rx) = bounded(1);
            cmd_tx
                .send(PipelineCommand::CaptureTestClip {
                    secs: secs.clamp(1, 10),
                    reply: tx,
                })
                .context("Pipeline thread is not running")?;
            let (clip_id, path) = rx.recv().context("Pipeline dropped test clip reply")??;
            Ok((clip_id, path.to_string_lossy().into_owned()))
        })();
        if !was_enabled {
            if let Err(e) = self.set_replay_enabled_inner(false, false) {
                tracing::warn!("Could not restore Instant Replay OFF after test clip: {e:#}");
            }
        }
        result
    }

    pub fn send_save_replay(&self, duration_secs: Option<u32>) {
        let delivered = self.live_cmd_tx().is_some_and(|tx| {
            tx.send(PipelineCommand::SaveReplay {
                duration_secs,
                reply: None,
            })
            .is_ok()
        });
        if !delivered {
            // A save hotkey that does nothing must say so instead of failing silently.
            self.ui_notifier.notify(DaemonUiEvent::PipelineError {
                message: "Nothing was saved: Instant Replay is not running. Turn it on to start buffering.".into(),
            });
        }
    }

    /// Takes a screenshot and waits until it is saved: its id and the PNG's path.
    pub fn take_screenshot_blocking(&self) -> Result<(String, String)> {
        let cmd_tx = self
            .live_cmd_tx()
            .ok_or_else(|| anyhow!("{SCREENSHOT_NOT_CAPTURING}"))?;
        let (tx, rx) = bounded(1);
        cmd_tx
            .send(PipelineCommand::TakeScreenshot { reply: Some(tx) })
            .context("Pipeline thread is not running")?;
        drop(cmd_tx);
        // Never wait without end: a request that is still in the queue when the recorder
        // stops (Instant Replay switched off, quitting) is not answered and, because the
        // queue outlives the thread, its reply channel does not close either.
        let (id, path) = match rx.recv_timeout(SCREENSHOT_REPLY_TIMEOUT) {
            Ok(answer) => answer?,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                return Err(anyhow!("No screenshot taken: the recorder did not answer in time"));
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(anyhow!("No screenshot taken: the recorder stopped"));
            }
        };
        Ok((id, path.to_string_lossy().into_owned()))
    }

    /// Takes a screenshot without waiting (hotkey, tray menu). Success and failure both
    /// come back as UI events.
    pub fn send_take_screenshot(&self) {
        let delivered = self
            .live_cmd_tx()
            .is_some_and(|tx| tx.send(PipelineCommand::TakeScreenshot { reply: None }).is_ok());
        if !delivered {
            // A hotkey that does nothing must say so instead of failing silently.
            self.ui_notifier.notify(DaemonUiEvent::PipelineError {
                message: format!("No screenshot taken: {SCREENSHOT_NOT_CAPTURING}."),
            });
        }
    }

    pub fn drop_marker(&self, label: Option<String>) -> Result<()> {
        let cmd_tx = self
            .live_cmd_tx()
            .ok_or_else(|| anyhow!("Instant Replay is currently OFF"))?;
        cmd_tx
            .send(PipelineCommand::DropMarker { label })
            .context("Pipeline thread is not running")
    }

    pub fn toggle_manual_record(&self) -> Result<()> {
        let cmd_tx = self
            .live_cmd_tx()
            .ok_or_else(|| anyhow!("Instant Replay is currently OFF"))?;
        cmd_tx
            .send(PipelineCommand::ToggleManualRecord)
            .context("Pipeline thread is not running")
    }

    pub fn set_paused(&self, paused: bool) -> Result<()> {
        let cmd_tx = self
            .live_cmd_tx()
            .ok_or_else(|| anyhow!("Instant Replay is currently OFF"))?;
        cmd_tx
            .send(PipelineCommand::SetPaused(paused))
            .context("Pipeline thread is not running")
    }

    pub fn update_config(&self, new_cfg: AppConfig) -> Result<()> {
        new_cfg.check_changed_paths(&self.config.read())?;
        new_cfg.save(&self.paths.config_file)?;
        let prev_enabled = self.config.read().replay_enabled;
        let next_enabled = new_cfg.replay_enabled;
        let old_disk_ring = {
            let old = self.config.read();
            (old.buffer.storage_mode == RingStorageMode::DiskCircular)
                .then(|| resolve_ring_path(&old, &self.paths))
        };
        let new_disk_ring = (new_cfg.buffer.storage_mode == RingStorageMode::DiskCircular)
            .then(|| resolve_ring_path(&new_cfg, &self.paths));

        *self.config.write() = new_cfg.clone();

        // With no pipeline running nobody else will clean up a ring file that the new
        // settings no longer use (a live pipeline does it itself on UpdateConfig).
        if self.live_cmd_tx().is_none() {
            if let Some(old_ring) = old_disk_ring.as_deref() {
                if new_disk_ring.as_deref() != Some(old_ring) {
                    remove_stale_ring_file(old_ring, new_disk_ring.as_deref());
                }
            }
        }

        if prev_enabled != next_enabled {
            self.set_replay_enabled(next_enabled)?;
        } else {
            if let Some(tx) = self.live_cmd_tx() {
                let _ = tx.send(PipelineCommand::UpdateConfig(Box::new(new_cfg)));
            } else if next_enabled {
                // Config says ON but the pipeline thread died earlier: bring it back.
                let _guard = self.lifecycle_lock.lock();
                self.spawn_pipeline_locked()?;
            }
        }

        self.ui_notifier.notify(DaemonUiEvent::ReloadHotkeys);
        Ok(())
    }

    /// Adds a non-game executable to `video.ignored_game_executables` and persists/applies immediately
    /// so LumaClip drops back to 0% GPU Standby if it was latching onto that app.
    pub fn ignore_game_exe(&self, exe_name: String) -> Result<()> {
        let requested = exe_name.trim().trim_matches('"').trim().to_string();
        if requested.is_empty() {
            return Err(anyhow!("Executable name cannot be empty"));
        }
        // A full path may be passed directly; otherwise it is the app being recorded and the
        // recorder knows where that program lives.
        let (name, full_path) = if requested.contains(['\\', '/']) {
            let name = Path::new(&requested)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| requested.clone());
            (name, Some(requested))
        } else {
            let tel = self.telemetry.read();
            let path = tel
                .active_game_exe
                .as_deref()
                .is_some_and(|active| active.eq_ignore_ascii_case(&requested))
                .then(|| tel.active_game_path.clone())
                .flatten();
            (requested, path)
        };
        if full_path.is_none() && name.eq_ignore_ascii_case(UNKNOWN_EXE_NAME) {
            // Every protected or elevated program shows up under this name, games with
            // anti-cheat included: ignoring it would switch detection off for all of them.
            return Err(anyhow!(
                "Windows does not let LumaClip see which program this window belongs to, so it cannot be put on the ignore list. To keep it from being recorded, add part of its window title under Privacy Guard in Settings."
            ));
        }
        let mut cfg = self.config.read().clone();
        if add_to_ignore_list(
            &mut cfg.video.ignored_game_executables,
            &mut cfg.video.forced_game_executables,
            &name,
            full_path.as_deref(),
        ) {
            self.update_config(cfg)?;
        }
        Ok(())
    }

    /// Releases the global hotkeys while the "press a key" capture in Settings is listening:
    /// Windows swallows a registered combination, so pressing a current hotkey there fired
    /// its action (saved a clip, toggled recording) instead of being captured. A suspension
    /// ends by itself after [`HOTKEY_SUSPEND_MAX`], so a window closed mid-capture can never
    /// leave the hotkeys dead.
    pub fn set_hotkeys_suspended(&self, suspended: bool) {
        let gen = self.hotkey_suspend_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.ui_notifier
            .notify(DaemonUiEvent::HotkeysSuspended { suspended });
        if suspended {
            let latest = Arc::clone(&self.hotkey_suspend_gen);
            let notifier = self.ui_notifier.clone();
            let _ = std::thread::Builder::new()
                .name("lumaclip-hotkey-resume".into())
                .spawn(move || {
                    std::thread::sleep(HOTKEY_SUSPEND_MAX);
                    if latest.load(Ordering::SeqCst) == gen {
                        notifier.notify(DaemonUiEvent::HotkeysSuspended { suspended: false });
                    }
                });
        }
    }

    /// Records that the first-run wizard was seen. Only this flag is written, on top of what
    /// is on disk: a whole-config write from here would also rewrite unrelated settings.
    pub fn mark_onboarding_completed(&self) -> Result<()> {
        // Memory first, then the file: see `AppConfig::update_on_disk`.
        self.config.write().onboarding_completed = true;
        let clips_dir = self.config.read().buffer.clips_dir.clone();
        AppConfig::update_on_disk(&self.paths.config_file, clips_dir, |on_disk| {
            let changed = !on_disk.onboarding_completed;
            on_disk.onboarding_completed = true;
            changed
        })?;
        Ok(())
    }

    /// Keeps the Export tab's choices for next time. Only this setting is written, on top
    /// of what is on disk. Returns what was written.
    pub fn remember_export_choices(
        &self,
        choices: lumaclip_core::OutputOptions,
    ) -> Result<lumaclip_core::OutputOptions> {
        let choices = choices.sanitized();
        // Memory first, then the file: see `AppConfig::update_on_disk`.
        self.config.write().export_choices = choices;
        let clips_dir = self.config.read().buffer.clips_dir.clone();
        AppConfig::remember_export_choices(&self.paths.config_file, clips_dir, choices)
    }

    /// One more attempt at saving the recordings that were set aside. Blocks until done.
    pub fn retry_unsaved_recordings(&self) -> UnsavedRetryOutcome {
        let cfg = self.config.read().clone();
        retry_unsaved_recordings(&cfg, &self.paths, &self.ui_notifier)
    }

    pub fn set_hotkey_warnings(&self, warnings: Vec<String>) {
        self.telemetry.write().hotkey_warnings = warnings;
    }

    pub fn telemetry_snapshot(&self) -> DaemonTelemetry {
        let mut tel = self.telemetry.read().clone();
        if tel.state == RecorderState::Off {
            tel.daemon_ram_mb = current_process_ram_mb();
        }
        // Kept apart from the rest: a save outlives the recorder thread that started it.
        tel.saves_in_progress = self.ui_notifier.saves_in_progress();
        tel
    }

    pub fn shutdown(&self) {
        let _guard = self.lifecycle_lock.lock();
        self.stop_pipeline_locked();
    }
}

impl Drop for RecorderHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Joins and clears a pipeline thread that has already exited on its own (GPU init failure,
/// fatal error, panic). Returns `true` if a dead thread was reaped. Leaving it in place made
/// every later "enable" a no-op and sent all commands into a closed channel.
fn reap_dead_pipeline(rt: &mut Option<PipelineRuntime>) -> bool {
    if rt.as_ref().is_some_and(|r| r.worker.is_finished()) {
        if let Some(dead) = rt.take() {
            let _ = dead.worker.join();
        }
        true
    } else {
        false
    }
}

/// Telemetry shown once the pipeline thread is gone: not armed, nothing buffered.
fn mark_pipeline_dead(telemetry: &RwLock<DaemonTelemetry>) {
    let mut tel = telemetry.write();
    tel.state = RecorderState::Off;
    tel.replay_enabled = false;
    tel.active_game = None;
    tel.active_game_exe = None;
    tel.active_game_path = None;
    tel.width = 0;
    tel.height = 0;
    tel.is_hdr = false;
    tel.buffered_secs = 0;
    tel.active_audio_tracks.clear();
    tel.audio_peak_db = -96.0;
}

/// A break between two captured frames longer than this ends the open GOP (same length as
/// the muxer's splice threshold, so the break is then cut out of saved clips).
const CAPTURE_GAP_SEAL_US: i64 = 2_000_000;

/// Where to end the open GOP when the next frame arrives long after the last one; `None`
/// for normal frame pacing.
fn capture_gap_seal_end(last_pts_us: i64, last_duration_us: i64, next_pts_us: i64) -> Option<i64> {
    let end_us = last_pts_us + last_duration_us.max(0);
    (next_pts_us - end_us > CAPTURE_GAP_SEAL_US).then_some(end_us)
}

/// A manual recording is refused when its spill folder has less free space than this.
const MANUAL_RECORD_MIN_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Folder for manual-recording spill files: the user's Temporary Buffer Folder when one is
/// set (the setting exists precisely to keep large temporary files off a small system
/// drive), otherwise the app cache folder.
fn manual_spill_dir(cfg: &AppConfig, paths: &LumaClipPaths) -> PathBuf {
    cfg.buffer
        .ring_dir
        .clone()
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| paths.cache_dir.clone())
}

/// Longest time the global hotkeys stay released for a hotkey capture.
const HOTKEY_SUSPEND_MAX: Duration = Duration::from_secs(30);

/// Removes a ring file that is no longer in use, unless it is the same file as the active
/// ring under another spelling (`D:\\Buf` vs `d:\\buf\\`): comparing the typed paths alone
/// would delete the live ring out from under the recorder. Returns true when nothing is left
/// to clean up.
fn remove_stale_ring_file(stale: &Path, active: Option<&Path>) -> bool {
    let Ok(stale_real) = std::fs::canonicalize(stale) else {
        return true; // already gone
    };
    if let Some(active) = active {
        match std::fs::canonicalize(active) {
            Ok(active_real) if active_real == stale_real => return true,
            Ok(_) => {}
            // The active ring cannot be resolved right now: do not risk it.
            Err(_) if active.exists() => return false,
            Err(_) => {}
        }
    }
    match std::fs::remove_file(&stale_real) {
        Ok(()) => true,
        Err(e) => {
            tracing::debug!("Could not remove unused ring file {}: {e}", stale.display());
            false
        }
    }
}

fn resolve_ring_path(cfg: &AppConfig, paths: &LumaClipPaths) -> PathBuf {
    cfg.buffer
        .ring_dir
        .as_ref()
        .map(|d| d.join("ring.luma"))
        .unwrap_or_else(|| paths.ring_file.clone())
}

fn spawn_ring_io_thread(
    mut writer: RingWriter,
    gop_rx: Receiver<GopChunk>,
    dropped_gops: Arc<AtomicU64>,
) -> Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("lumaclip-ring-io".into())
        .spawn(move || {
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
            }
            while let Ok(gop) = gop_rx.recv() {
                if let Err(e) = writer.push_gop(gop) {
                    dropped_gops.fetch_add(1, Ordering::Relaxed);
                    tracing::error!("Failed to flush GOP to circular ring: {e:#}");
                }
            }
        })
        .context("Failed to spawn lumaclip-ring-io thread")
}

fn sdr_white_for_epoch(epoch: ColorSpaceEpoch) -> f32 {
    match epoch {
        ColorSpaceEpoch::HdrRec2020Pq {
            sdr_white_level_nits,
            ..
        } => sdr_white_level_nits,
        ColorSpaceEpoch::SdrRec709 => 80.0,
    }
}

struct ActivePipeline {
    capturer: ActiveCapturer,
    shader_pipe: Option<ColorConvertPipeline>,
    encoder: Option<NvencEncoder>,
    seq_header: Vec<u8>,
    out_w: u32,
    out_h: u32,
    use_p010: bool,
    current_epoch: ColorSpaceEpoch,
    current_pixel_format: CapturePixelFormat,
    encode_params: lumaclip_core::ResolvedEncodeParams,
    pacer: CfrFramePacer,
    audio_mgr: AudioCaptureManager,
    audio_tx: Sender<EncodedAudioPacket>,
    audio_rx: Receiver<EncodedAudioPacket>,
    first_video_pts_us: Option<i64>,
    cur_video: Vec<StoredVideoPacket>,
    cur_audio: Vec<StoredAudioPacket>,
    cur_markers: Vec<HighlightMarker>,
    cur_gop_start_us: i64,
    needs_gpu_rebuild: bool,
    /// `ActiveCapturer::frame_serial` of the picture that was converted last. While the
    /// capturer still reports it, the converted frame is encoded again as it is.
    converted_serial: Option<u64>,
    /// A sample for the HDR brightness histogram was due on a tick that converted
    /// nothing; the next conversion takes it.
    hist_owed: bool,
}

impl ActivePipeline {
    fn start(
        gpu: &GpuDeviceContext,
        cfg: &AppConfig,
        sticky_game: Option<&StickyGame>,
        active_game_pid: u32,
    ) -> Result<Self> {
        let capturer = if let Some(sg) = sticky_game {
            if cfg.video.capture_mode == CaptureMode::WgcGameWindow {
                match WgcWindowCapturer::attach(
                    gpu.clone(),
                    HWND(sg.hwnd_raw as *mut _),
                    cfg.video.capture_cursor,
                    cfg.video.fps,
                ) {
                    Ok(wgc) => {
                        tracing::info!(
                            "Locked WGC Game-Window Capture onto '{}' (PID {}) — survives alt-tab!",
                            sg.name,
                            active_game_pid
                        );
                        ActiveCapturer::Wgc {
                            cap: wgc,
                            hwnd_raw: sg.hwnd_raw,
                        }
                    }
                    Err(e) => {
                        tracing::warn!(
                            "WGC attach failed ({e:#}), falling back to DXGI monitor capture for '{}'",
                            sg.name
                        );
                        ActiveCapturer::Dxgi(DxgiOutputCapturer::new(
                            gpu.clone(),
                            cfg.video.monitor_index,
                            cfg.video.capture_cursor,
                        )?)
                    }
                }
            } else {
                ActiveCapturer::Dxgi(DxgiOutputCapturer::new(
                    gpu.clone(),
                    cfg.video.monitor_index,
                    cfg.video.capture_cursor,
                )?)
            }
        } else {
            ActiveCapturer::Dxgi(DxgiOutputCapturer::new(
                gpu.clone(),
                cfg.video.monitor_index,
                cfg.video.capture_cursor,
            )?)
        };

        let (src_w, src_h) = capturer.dimensions();
        let (out_w, out_h) = cfg.video.resolution.resolve_dimensions(src_w, src_h);
        let current_epoch = capturer.color_epoch();
        let current_pixel_format = capturer.pixel_format();
        let use_p010 = current_epoch.is_hdr() || cfg.video.ten_bit_sdr;

        let shader_pipe = ColorConvertPipeline::new(gpu.clone(), out_w, out_h, use_p010)?;
        let encode_params = cfg.video.resolve_encode_params(out_w, out_h);
        let encoder = NvencEncoder::new(
            &gpu.device,
            &shader_pipe.pool_textures(),
            NvencSessionConfig {
                width: out_w,
                height: out_h,
                fps: cfg.video.fps,
                codec: cfg.video.codec,
                input_format: shader_pipe.output_format(),
                color_epoch: current_epoch,
                rate_control: encode_params,
            },
        )?;
        let seq_header = encoder.sequence_params().unwrap_or_default();

        let pacer = CfrFramePacer::new(cfg.video.fps)?;

        // Start multi-track WASAPI audio capture AFTER GPU/NVENC init so audio doesn't race ahead.
        let (audio_tx, audio_rx) = bounded::<EncodedAudioPacket>(2048);
        let audio_mgr = AudioCaptureManager::start(&cfg.audio, audio_tx.clone())?;
        audio_mgr.set_active_game_pid(active_game_pid);

        Ok(Self {
            capturer,
            shader_pipe: Some(shader_pipe),
            encoder: Some(encoder),
            seq_header,
            out_w,
            out_h,
            use_p010,
            current_epoch,
            current_pixel_format,
            encode_params,
            pacer,
            audio_mgr,
            audio_tx,
            audio_rx,
            first_video_pts_us: None,
            cur_video: Vec::with_capacity(
                (cfg.video.fps as usize) * (DEFAULT_GOP_SECS as usize) + 4,
            ),
            cur_audio: Vec::with_capacity(256),
            cur_markers: Vec::new(),
            cur_gop_start_us: qpc_now_us(),
            needs_gpu_rebuild: false,
            converted_serial: None,
            hist_owed: false,
        })
    }
}

struct TestCaptureState {
    target_secs: u32,
    target_frames: u32,
    encoded_frames: u32,
    deadline: Instant,
    reply: Sender<Result<(String, PathBuf)>>,
}

fn ring_bitrate_hint_kbps(cfg: &AppConfig) -> u32 {
    let hint_h = match cfg.video.resolution {
        ResolutionPreset::P1080 => 1080,
        ResolutionPreset::P1440 => 1440,
        ResolutionPreset::P2160 | ResolutionPreset::Native => 2160,
    };
    // Only the bitrate is read, and that follows the height.
    cfg.video.resolve_encode_params(hint_h * 16 / 9, hint_h).max_bitrate_kbps
}

/// Chooses the effective hardware 10-bit codec for the active GPU, automatically falling back
/// from AV1 10-bit to HEVC 10-bit on RTX 20/30-series GPUs.
pub fn select_effective_codec(
    requested: lumaclip_core::VideoCodec,
    supports_av1_10bit: bool,
    supports_hevc_10bit: bool,
) -> Result<lumaclip_core::VideoCodec> {
    use lumaclip_core::VideoCodec;
    match (requested, supports_av1_10bit, supports_hevc_10bit) {
        (VideoCodec::Av110Bit, true, _) => Ok(VideoCodec::Av110Bit),
        (VideoCodec::Av110Bit, false, true) => Ok(VideoCodec::Hevc10Bit),
        (VideoCodec::Hevc10Bit, _, true) => Ok(VideoCodec::Hevc10Bit),
        (VideoCodec::Hevc10Bit, true, false) => Ok(VideoCodec::Av110Bit),
        (_, false, false) => Err(anyhow!(
            "No hardware 10-bit AV1 or HEVC NVENC encoder detected on this GPU. LumaClip requires an NVIDIA RTX GPU (RTX 40+ for AV1 10-bit, or RTX 20/30 for HEVC 10-bit)."
        )),
    }
}

fn run_pipeline_thread(
    paths: LumaClipPaths,
    config_arc: Arc<RwLock<AppConfig>>,
    telemetry_arc: Arc<RwLock<DaemonTelemetry>>,
    cmd_rx: Receiver<PipelineCommand>,
    stop_flag: Arc<AtomicBool>,
    ui_notifier: UiNotifier,
) -> Result<()> {
    let mut gpu = GpuDeviceContext::create_nvidia()?;
    let caps = NvencEncoder::probe_capabilities(&gpu.device)?;
    tracing::info!(
        "RTX NVENC Capabilities: driver {}.{} | AV1-10bit={} | HEVC-10bit={} | SplitFrame={}",
        caps.driver_nvenc_version.0,
        caps.driver_nvenc_version.1,
        caps.supports_av1_10bit,
        caps.supports_hevc_10bit,
        caps.supports_split_frame
    );

    let mut cfg = config_arc.read().clone();
    let effective_codec = select_effective_codec(
        cfg.video.codec,
        caps.supports_av1_10bit,
        caps.supports_hevc_10bit,
    )?;
    if effective_codec != cfg.video.codec {
        tracing::warn!(
            "GPU does not support {:?}; auto-falling back to {:?} (RTX 20/30 compatibility)",
            cfg.video.codec,
            effective_codec
        );
        cfg.video.codec = effective_codec;
        *config_arc.write() = cfg.clone();
        // Persist only the codec: `cfg` may carry in-memory overrides (the smoke test forces
        // replay and desktop recording on) that must not leak into the user's config file.
        let persisted = AppConfig::update_on_disk(
            &paths.config_file,
            cfg.buffer.clips_dir.clone(),
            |on_disk| {
                let changed = on_disk.video.codec != effective_codec;
                on_disk.video.codec = effective_codec;
                changed
            },
        );
        if let Err(e) = persisted {
            tracing::warn!("Could not persist codec fallback: {e:#}");
        }
        telemetry_arc.write().codec = effective_codec;
        ui_notifier.notify(DaemonUiEvent::StatusChanged);
    }

    // Open split circular disk ring: RingWriter belongs exclusively to `lumaclip-ring-io`,
    // while `RingSnapshotter` stays non-blocking for telemetry and off-thread save muxers.
    // Kept alive even in Game-Only Standby so post-game Alt+F10 saves remain instant.
    let mut ring_max_bitrate_kbps = ring_bitrate_hint_kbps(&cfg);
    let ring_path = resolve_ring_path(&cfg, &paths);
    let (ring_writer, mut ring_snapshotter) = open_split(
        cfg.buffer.storage_mode,
        &ring_path,
        cfg.buffer.replay_duration_secs,
        ring_max_bitrate_kbps,
    )?;

    let dropped_gops = Arc::new(AtomicU64::new(0));
    let (mut gop_tx, gop_rx) = bounded::<GopChunk>(8);
    let mut io_thread = Some(spawn_ring_io_thread(
        ring_writer,
        gop_rx,
        Arc::clone(&dropped_gops),
    )?);

    let mut active_pipe: Option<ActivePipeline> = None;
    let mut pending_cmd: Option<PipelineCommand> = None;
    let mut test_capture: Option<TestCaptureState> = None;

    let mut paused = false;
    let mut was_halted = false;
    let mut manual_recording = false;
    let mut manual_spill: Option<GopSpillFile> = None;
    let mut dropped_frames = 0u64;
    // Recorded frames that were the frame before, encoded again (see step 9 of the loop).
    let mut repeated_frames = 0u64;
    let mut gop_counter = 0u64;

    let mut sticky_game: Option<StickyGame> = None;
    let mut game_qualifier = GameQualifier::default();
    let mut active_game_name = String::from("Desktop");
    let mut active_game_exe = String::from("explorer.exe");
    let mut active_game_path: Option<String> = None;
    let mut last_game_name = String::from("Desktop");
    let mut last_game_exe = String::from("explorer.exe");
    let mut active_game_pid: u32 = 0;
    let mut privacy_blanked = false;
    let mut last_game_poll = Instant::now() - Duration::from_secs(1);
    let mut last_spike_us = 0i64;
    let mut last_paused_tel_update = Instant::now();
    let mut last_tel_update = Instant::now();

    let mut save_workers: Vec<JoinHandle<()>> = Vec::new();
    let mut pipeline_start_failures = 0u32;
    let mut encoder_failures = 0u32;
    let mut encoder_retry_at = Instant::now();
    let mut last_hotkey_save_at: Option<Instant> = None;
    // A screenshot waits here for the next captured frame, then for the graphics card to
    // copy that frame out, and is then handed to a worker thread.
    let mut shot_request: Option<ScreenshotRequest> = None;
    let mut shot_in_flight: Option<ScreenshotInFlight> = None;
    let mut last_hotkey_shot_at: Option<Instant> = None;
    let shots_being_saved = Arc::new(AtomicUsize::new(0));

    // Finish saving manual recordings that a crash or a failed save left on disk.
    if let Some(h) = recover_orphaned_manual_spills(
        cfg.clone(),
        paths.clone(),
        ui_notifier.clone(),
        ORPHAN_SPILL_MIN_AGE,
    ) {
        save_workers.push(h);
    }
    // And one more try at the recordings an earlier version gave up on.
    if let Some(h) = retry_unsaved_after_update(
        cfg.clone(),
        paths.clone(),
        ui_notifier.clone(),
        APP_VERSION,
    ) {
        save_workers.push(h);
    }

    let mut active_disk_ring: Option<PathBuf> =
        (cfg.buffer.storage_mode == RingStorageMode::DiskCircular).then(|| ring_path.clone());
    let mut stale_ring_file: Option<PathBuf> = None;

    while !stop_flag.load(Ordering::Relaxed) {
        reap_finished_workers(&mut save_workers);
        if save_workers.is_empty() {
            if let Some(stale) = stale_ring_file.take() {
                if !remove_stale_ring_file(&stale, active_disk_ring.as_deref()) {
                    stale_ring_file = Some(stale);
                }
            }
        }

        // A screenshot that was asked for: give up if no frame came, hand over once the
        // graphics card has copied the frame out. Checked here so it also happens when
        // capture stops or pauses in between.
        if shot_request
            .as_ref()
            .is_some_and(|r| r.asked_at.elapsed() > SCREENSHOT_STEP_TIMEOUT)
        {
            let req = shot_request.take().expect("checked above");
            fail_screenshot(req.reply, &ui_notifier, "no frame arrived from the capture");
        }
        if let Some(in_flight) = shot_in_flight.take() {
            match in_flight.grab.is_ready() {
                Ok(true) => {
                    if let Some(h) = spawn_screenshot_worker(
                        in_flight,
                        cfg.clone(),
                        paths.clone(),
                        ui_notifier.clone(),
                        shots_being_saved.clone(),
                    ) {
                        save_workers.push(h);
                    }
                }
                Ok(false) if in_flight.grab.age() <= SCREENSHOT_STEP_TIMEOUT => {
                    shot_in_flight = Some(in_flight);
                }
                Ok(false) => fail_screenshot(
                    in_flight.reply,
                    &ui_notifier,
                    "the graphics card did not hand over the frame",
                ),
                Err(e) => fail_screenshot(in_flight.reply, &ui_notifier, &format!("{e:#}")),
            }
        }

        // 1. Drain control commands
        while let Some(cmd) = pending_cmd.take().or_else(|| cmd_rx.try_recv().ok()) {
            match cmd {
                PipelineCommand::Shutdown => {
                    stop_flag.store(true, Ordering::Relaxed);
                    break;
                }
                PipelineCommand::SetPaused(p) => {
                    paused = p;
                    tracing::info!("Capture paused={paused}");
                }
                PipelineCommand::DropMarker { label } => {
                    if let Some(ref mut ap) = active_pipe {
                        let ts_ms = (qpc_now_us() / 1000).max(0) as u64;
                        let is_hotkey = label.is_none();
                        let label_text = label.clone().unwrap_or_else(|| "Highlight Pin".into());
                        ap.cur_markers.push(HighlightMarker {
                            id: Uuid::new_v4().to_string(),
                            timestamp_ms: ts_ms,
                            kind: MarkerKind::ManualPin,
                            label,
                        });
                        tracing::info!("Dropped highlight marker at {ts_ms} ms");
                        if is_hotkey {
                            ui_notifier.notify(DaemonUiEvent::MarkerDropped {
                                label: format!("{label_text} in {active_game_name}"),
                            });
                        }
                    } else {
                        tracing::debug!("Ignoring DropMarker while in Game-Only Standby");
                    }
                }
                PipelineCommand::ToggleManualRecord => {
                    if !manual_recording {
                        if !can_start_manual_recording(
                            sticky_game.is_some(),
                            cfg.video.allow_desktop_recording,
                        ) {
                            tracing::info!(
                                "Blocked manual recording start in Game-Only Standby (no active game detected)"
                            );
                            ui_notifier.notify(DaemonUiEvent::PipelineError {
                                message: "No active game detected — launch a game or enable Allow Desktop Recording in Settings".into(),
                            });
                        } else {
                            let spill_dir = manual_spill_dir(&cfg, &paths);
                            let spill_path = spill_dir
                                .join(format!("manual_{}.luma", Uuid::new_v4().simple()));
                            let free = free_space_bytes(&spill_dir);
                            if free.is_some_and(|b| b < MANUAL_RECORD_MIN_FREE_BYTES) {
                                ui_notifier.notify(DaemonUiEvent::PipelineError {
                                    message: format!(
                                        "Not enough free space to start recording: {} has under {} GB free. Free up space or change the Temporary Buffer Folder in Settings.",
                                        spill_dir.display(),
                                        MANUAL_RECORD_MIN_FREE_BYTES / (1024 * 1024 * 1024)
                                    ),
                                });
                                continue;
                            }
                            match GopSpillFile::create(&spill_path) {
                                Ok(spill) => {
                                    manual_spill = Some(spill);
                                    manual_recording = true;
                                    tracing::info!(
                                        "Started disk-spilled manual recording at {}",
                                        spill_path.display()
                                    );
                                    ui_notifier.notify(DaemonUiEvent::ManualRecordToggled {
                                        recording: true,
                                    });
                                }
                                Err(e) => {
                                    tracing::error!(
                                        "Failed to create manual recording spill file: {e:#}"
                                    );
                                    ui_notifier.notify(DaemonUiEvent::PipelineError {
                                        message: format!("Failed to start manual recording: {e:#}"),
                                    });
                                }
                            }
                        }
                    } else {
                        let (save_game, save_exe) = if sticky_game.is_some() {
                            (active_game_name.clone(), active_game_exe.clone())
                        } else {
                            ("Desktop".to_string(), "explorer.exe".to_string())
                        };
                        finalize_manual_recording(
                            active_pipe.as_mut(),
                            &mut gop_counter,
                            &gop_tx,
                            &dropped_gops,
                            &cfg,
                            &paths,
                            &mut manual_recording,
                            &mut manual_spill,
                            save_game,
                            save_exe,
                            &ui_notifier,
                            &mut save_workers,
                            true,
                        );
                    }
                }
                PipelineCommand::SaveReplay {
                    duration_secs,
                    reply,
                } => {
                    // Hotkey-origin saves (no reply channel): mashing the key must not write
                    // several full copies of the same footage.
                    if reply.is_none() {
                        if last_hotkey_save_at
                            .is_some_and(|t| t.elapsed() < Duration::from_millis(1500))
                        {
                            tracing::info!("Ignoring repeated Save Replay within 1.5 s");
                            continue;
                        }
                        last_hotkey_save_at = Some(Instant::now());
                    }
                    let dur = duration_secs.unwrap_or(cfg.buffer.replay_duration_secs);
                    let notify_event = reply.is_none();
                    let desktop_active = sticky_game.is_none()
                        && (cfg.video.allow_desktop_recording
                            || manual_recording
                            || test_capture.is_some());
                    let (save_game, save_exe) = if sticky_game.is_some() || desktop_active {
                        (active_game_name.clone(), active_game_exe.clone())
                    } else {
                        (last_game_name.clone(), last_game_exe.clone())
                    };
                    // Said now, before the newest footage is even flushed: until the clip
                    // is in the library this is the only sign that the key did something.
                    let ticket = ui_notifier.begin_save(SaveKind::Replay, &save_game);
                    // Flush the in-progress GOP first: without this the clip would end at the
                    // last 3-second GOP boundary and miss the 0-3 s right before the hotkey.
                    // The next encoded frame is forced to IDR because `cur_video` is now empty.
                    // If nothing needs flushing, still wait briefly for the newest GOP already
                    // handed to the ring I/O thread (a second save in the same instant, or a
                    // save right after the standby teardown flush).
                    let mut wait_for_gop: Option<(u64, Duration)> = gop_counter
                        .checked_sub(1)
                        .map(|last_id| (last_id, Duration::from_millis(300)));
                    if let Some(ap) = active_pipe.as_mut() {
                        if !ap.cur_video.is_empty() {
                            let flush_end_us = qpc_now_us().max(ap.cur_gop_start_us + 1);
                            wait_for_gop = Some((gop_counter, Duration::from_millis(1500)));
                            flush_current_gop(
                                &mut gop_counter,
                                ap.cur_gop_start_us,
                                flush_end_us,
                                ap.out_w,
                                ap.out_h,
                                cfg.video.fps,
                                cfg.video.codec,
                                ap.current_epoch,
                                &ap.seq_header,
                                ap.shader_pipe.as_mut(),
                                &mut ap.cur_video,
                                &mut ap.cur_audio,
                                &mut ap.cur_markers,
                                manual_recording,
                                &mut manual_spill,
                                &gop_tx,
                                &dropped_gops,
                            );
                            ap.cur_gop_start_us = flush_end_us;
                        }
                    }
                    let handle = spawn_replay_save_job(
                        ring_snapshotter.clone(),
                        wait_for_gop,
                        dur,
                        save_game,
                        save_exe,
                        cfg.clone(),
                        paths.clone(),
                        notify_event,
                        ui_notifier.clone(),
                        reply,
                        ticket,
                    );
                    if let Some(h) = handle {
                        save_workers.push(h);
                    }
                }
                PipelineCommand::TakeScreenshot { reply } => {
                    // Hotkey-origin (no reply channel): a held or mashed key must not write
                    // a row of identical pictures.
                    if reply.is_none() {
                        if last_hotkey_shot_at
                            .is_some_and(|t| t.elapsed() < Duration::from_millis(500))
                        {
                            continue;
                        }
                        last_hotkey_shot_at = Some(Instant::now());
                    }
                    let refusal = if paused {
                        Some("capture is paused")
                    } else if privacy_blanked {
                        Some("Privacy Guard is hiding this window")
                    } else if active_pipe.is_none() {
                        Some(SCREENSHOT_NOT_CAPTURING)
                    } else if shot_request.is_some() || shot_in_flight.is_some() {
                        Some("a screenshot is already being taken")
                    } else if shots_being_saved.load(Ordering::Relaxed) >= MAX_SCREENSHOTS_BEING_SAVED
                    {
                        Some("earlier screenshots are still being saved")
                    } else {
                        None
                    };
                    match refusal {
                        Some(why) => fail_screenshot(reply, &ui_notifier, why),
                        None => {
                            shot_request = Some(ScreenshotRequest {
                                asked_at: Instant::now(),
                                reply,
                            })
                        }
                    }
                }
                PipelineCommand::CaptureTestClip { secs, reply } => {
                    if test_capture.is_some() {
                        let _ = reply.send(Err(anyhow!(
                            "A test clip capture is already in progress"
                        )));
                    } else {
                        let target_secs = secs.clamp(1, 10);
                        let target_frames = target_secs.saturating_mul(cfg.video.fps.max(1));
                        tracing::info!("Starting {target_secs}s test clip capture ({target_frames} frames)");
                        test_capture = Some(TestCaptureState {
                            target_secs,
                            target_frames,
                            encoded_frames: 0,
                            deadline: Instant::now() + Duration::from_secs(15),
                            reply,
                        });
                    }
                }
                PipelineCommand::UpdateConfig(new_cfg) => {
                    let mut new_cfg = *new_cfg;
                    if let Ok(effective) = select_effective_codec(
                        new_cfg.video.codec,
                        caps.supports_av1_10bit,
                        caps.supports_hevc_10bit,
                    ) {
                        if effective != new_cfg.video.codec {
                            tracing::warn!(
                                "GPU does not support {:?}; auto-falling back to {:?}",
                                new_cfg.video.codec,
                                effective
                            );
                            new_cfg.video.codec = effective;
                            // Only the codec goes to the file: this copy of the settings
                            // came through a queue and may be older than what is on disk.
                            let _ = AppConfig::update_on_disk(
                                &paths.config_file,
                                new_cfg.buffer.clips_dir.clone(),
                                |on_disk| {
                                    let changed = on_disk.video.codec != effective;
                                    on_disk.video.codec = effective;
                                    changed
                                },
                            );
                        }
                    }
                    let old_cfg = cfg.clone();

                    let hotkeys_changed = new_cfg.hotkeys.save_replay
                        != old_cfg.hotkeys.save_replay
                        || new_cfg.hotkeys.drop_marker != old_cfg.hotkeys.drop_marker
                        || new_cfg.hotkeys.toggle_manual_record
                            != old_cfg.hotkeys.toggle_manual_record
                        || new_cfg.hotkeys.toggle_replay != old_cfg.hotkeys.toggle_replay;
                    if hotkeys_changed {
                        *config_arc.write() = new_cfg.clone();
                        ui_notifier.notify(DaemonUiEvent::ReloadHotkeys);
                    }

                    // The ring is always sized from the config-level hint. Comparing it against
                    // the live encoder's bitrate made every settings save look like a ring
                    // change on non-4K outputs and wiped the whole replay buffer.
                    let target_ring_bitrate_kbps = ring_bitrate_hint_kbps(&new_cfg);

                    if let Some(ref mut ap) = active_pipe {
                        // 1. Capture source / cursor / monitor changes
                        let cap_changed = new_cfg.video.capture_mode != old_cfg.video.capture_mode
                            || new_cfg.video.monitor_index != old_cfg.video.monitor_index
                            || new_cfg.video.capture_cursor != old_cfg.video.capture_cursor;
                        if cap_changed {
                            if new_cfg.video.capture_mode == CaptureMode::WgcGameWindow {
                                if let Some(ref sg) = sticky_game {
                                    match WgcWindowCapturer::attach(
                                        gpu.clone(),
                                        HWND(sg.hwnd_raw as *mut _),
                                        new_cfg.video.capture_cursor,
                                        new_cfg.video.fps,
                                    ) {
                                        Ok(wgc) => {
                                            ap.capturer = ActiveCapturer::Wgc {
                                                cap: wgc,
                                                hwnd_raw: sg.hwnd_raw,
                                            };
                                        }
                                        Err(e) => {
                                            tracing::warn!(
                                                "WGC re-attach failed on UpdateConfig ({e:#}); falling back to DXGI"
                                            );
                                            if let Ok(dxgi) = DxgiOutputCapturer::new(
                                                gpu.clone(),
                                                new_cfg.video.monitor_index,
                                                new_cfg.video.capture_cursor,
                                            ) {
                                                ap.capturer = ActiveCapturer::Dxgi(dxgi);
                                            }
                                        }
                                    }
                                } else if let Ok(dxgi) = DxgiOutputCapturer::new(
                                    gpu.clone(),
                                    new_cfg.video.monitor_index,
                                    new_cfg.video.capture_cursor,
                                ) {
                                    ap.capturer = ActiveCapturer::Dxgi(dxgi);
                                }
                            } else if let Ok(dxgi) = DxgiOutputCapturer::new(
                                gpu.clone(),
                                new_cfg.video.monitor_index,
                                new_cfg.video.capture_cursor,
                            ) {
                                ap.capturer = ActiveCapturer::Dxgi(dxgi);
                            } else {
                                tracing::warn!(
                                    "Failed to switch capture monitor/mode on UpdateConfig"
                                );
                            }
                        }

                        // 2. FPS pacer change
                        if new_cfg.video.fps != old_cfg.video.fps {
                            match CfrFramePacer::new(new_cfg.video.fps) {
                                Ok(new_pacer) => ap.pacer = new_pacer,
                                Err(e) => tracing::warn!("Failed to rebuild CFR pacer: {e:#}"),
                            }
                            // A capturer attached just above already has the new rate.
                            ap.capturer.set_target_fps(new_cfg.video.fps);
                        }

                        // 3. Audio config change
                        let audio_changed = new_cfg.audio.capture_game_track
                            != old_cfg.audio.capture_game_track
                            || new_cfg.audio.capture_voice_track
                                != old_cfg.audio.capture_voice_track
                            || new_cfg.audio.capture_mic_track != old_cfg.audio.capture_mic_track
                            || new_cfg.audio.capture_other_desktop_track
                                != old_cfg.audio.capture_other_desktop_track
                            || new_cfg.audio.voice_app_executables
                                != old_cfg.audio.voice_app_executables
                            || new_cfg.audio.mic_device_id != old_cfg.audio.mic_device_id
                            || new_cfg.audio.aac_bitrate_kbps != old_cfg.audio.aac_bitrate_kbps;
                        if audio_changed {
                            // Drop old audio manager first by replacing with a dummy/restarting cleanly
                            let new_mgr =
                                match AudioCaptureManager::start(&new_cfg.audio, ap.audio_tx.clone())
                                {
                                    Ok(mgr) => Some(mgr),
                                    Err(e) => {
                                        tracing::error!(
                                            "Failed to start updated AudioCaptureManager: {e:#}"
                                        );
                                        None
                                    }
                                };
                            if let Some(mgr) = new_mgr {
                                ap.audio_mgr = mgr;
                                while ap.audio_rx.try_recv().is_ok() {}
                                ap.audio_mgr.set_active_game_pid(active_game_pid);
                            }
                        }

                        // 4. Video shader + NVENC rebuild (drop encoder BEFORE shader_pipe.reconfigure!)
                        let (sw, sh) = ap.capturer.dimensions();
                        let (target_w, target_h) =
                            new_cfg.video.resolution.resolve_dimensions(sw, sh);
                        let new_epoch = ap.capturer.color_epoch();
                        let new_px_fmt = ap.capturer.pixel_format();
                        let target_p010 = new_epoch.is_hdr() || new_cfg.video.ten_bit_sdr;
                        let new_encode_params =
                            new_cfg.video.resolve_encode_params(target_w, target_h);

                        let video_reconfig_needed = target_w != ap.out_w
                            || target_h != ap.out_h
                            || target_p010 != ap.use_p010
                            || new_epoch != ap.current_epoch
                            || new_px_fmt != ap.current_pixel_format
                            || new_cfg.video.fps != old_cfg.video.fps
                            || new_cfg.video.codec != old_cfg.video.codec
                            || new_encode_params != ap.encode_params;

                        if video_reconfig_needed {
                            if !ap.cur_video.is_empty() {
                                flush_current_gop(
                                    &mut gop_counter,
                                    ap.cur_gop_start_us,
                                    qpc_now_us().max(ap.cur_gop_start_us + 1),
                                    ap.out_w,
                                    ap.out_h,
                                    cfg.video.fps,
                                    cfg.video.codec,
                                    ap.current_epoch,
                                    &ap.seq_header,
                                    ap.shader_pipe.as_mut(),
                                    &mut ap.cur_video,
                                    &mut ap.cur_audio,
                                    &mut ap.cur_markers,
                                    manual_recording,
                                    &mut manual_spill,
                                    &gop_tx,
                                    &dropped_gops,
                                );
                            }
                            ap.cur_gop_start_us = qpc_now_us();
                            // Whatever was converted was made for the old settings.
                            ap.converted_serial = None;
                            ap.hist_owed = false;

                            // Critical: drop NVENC before shader_pipe reallocates registered pool textures!
                            ap.encoder = None;
                            if let Some(ref mut sp) = ap.shader_pipe {
                                if let Err(e) = sp.reconfigure(target_w, target_h, target_p010) {
                                    tracing::warn!(
                                        "Shader reconfigure failed on UpdateConfig: {e:#}"
                                    );
                                } else {
                                    match NvencEncoder::new(
                                        &gpu.device,
                                        &sp.pool_textures(),
                                        NvencSessionConfig {
                                            width: target_w,
                                            height: target_h,
                                            fps: new_cfg.video.fps,
                                            codec: new_cfg.video.codec,
                                            input_format: sp.output_format(),
                                            color_epoch: new_epoch,
                                            rate_control: new_encode_params,
                                        },
                                    ) {
                                        Ok(enc) => {
                                            ap.seq_header =
                                                enc.sequence_params().unwrap_or_default();
                                            ap.encoder = Some(enc);
                                            ap.out_w = target_w;
                                            ap.out_h = target_h;
                                            ap.use_p010 = target_p010;
                                            ap.current_epoch = new_epoch;
                                            ap.current_pixel_format = new_px_fmt;
                                            ap.encode_params = new_encode_params;
                                        }
                                        Err(e) => {
                                            tracing::warn!(
                                                "NVENC rebuild failed on UpdateConfig: {e:#}"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // 5. Circular ring reopen if mode / duration / dir / bitrate changed
                    let old_ring_path = resolve_ring_path(&old_cfg, &paths);
                    let new_ring_path = resolve_ring_path(&new_cfg, &paths);
                    let ring_changed = new_cfg.buffer.storage_mode != old_cfg.buffer.storage_mode
                        || new_cfg.buffer.replay_duration_secs
                            != old_cfg.buffer.replay_duration_secs
                        || new_ring_path != old_ring_path
                        || target_ring_bitrate_kbps != ring_max_bitrate_kbps;
                    if ring_changed {
                        let (new_gop_tx, new_gop_rx) = bounded::<GopChunk>(8);
                        drop(std::mem::replace(&mut gop_tx, new_gop_tx));
                        if let Some(h) = io_thread.take() {
                            let _ = h.join();
                        }
                        match open_split(
                            new_cfg.buffer.storage_mode,
                            &new_ring_path,
                            new_cfg.buffer.replay_duration_secs,
                            target_ring_bitrate_kbps,
                        ) {
                            Ok((new_writer, new_snap)) => {
                                ring_snapshotter = new_snap;
                                ring_max_bitrate_kbps = target_ring_bitrate_kbps;
                                io_thread = Some(spawn_ring_io_thread(
                                    new_writer,
                                    new_gop_rx,
                                    Arc::clone(&dropped_gops),
                                )?);
                                // The previous pre-allocated ring file (up to several GB of
                                // decodable footage) is no longer used: remove it.
                                let old_ring_unused = old_cfg.buffer.storage_mode
                                    == RingStorageMode::DiskCircular
                                    && (new_ring_path != old_ring_path
                                        || new_cfg.buffer.storage_mode
                                            == RingStorageMode::RamOnly);
                                active_disk_ring = (new_cfg.buffer.storage_mode
                                    == RingStorageMode::DiskCircular)
                                    .then(|| new_ring_path.clone());
                                if old_ring_unused {
                                    // A running save may still be reading the old file:
                                    // the main loop removes it once the workers are done.
                                    stale_ring_file = Some(old_ring_path.clone());
                                }
                            }
                            Err(e) => {
                                tracing::error!("Failed to reopen ring on UpdateConfig: {e:#}");
                                ui_notifier.notify(DaemonUiEvent::PipelineError {
                                    message: format!(
                                        "Could not use the replay buffer file at {} ({e:#}). Buffering in memory for now - check the Temporary Buffer Folder in Settings.",
                                        new_ring_path.display()
                                    ),
                                });
                                let (fallback_tx, fallback_rx) = bounded::<GopChunk>(8);
                                gop_tx = fallback_tx;
                                if let Ok((w, s)) = open_split(
                                    RingStorageMode::RamOnly,
                                    &new_ring_path,
                                    new_cfg.buffer.replay_duration_secs,
                                    target_ring_bitrate_kbps,
                                ) {
                                    ring_snapshotter = s;
                                    ring_max_bitrate_kbps = target_ring_bitrate_kbps;
                                    io_thread = Some(spawn_ring_io_thread(
                                        w,
                                        fallback_rx,
                                        Arc::clone(&dropped_gops),
                                    )?);
                                }
                            }
                        }
                    }

                    if manual_recording
                        && sticky_game.is_none()
                        && !new_cfg.video.allow_desktop_recording
                    {
                        finalize_manual_recording(
                            active_pipe.as_mut(),
                            &mut gop_counter,
                            &gop_tx,
                            &dropped_gops,
                            &cfg,
                            &paths,
                            &mut manual_recording,
                            &mut manual_spill,
                            "Desktop".to_string(),
                            "explorer.exe".to_string(),
                            &ui_notifier,
                            &mut save_workers,
                            true,
                        );
                    }

                    // An app that was only being recorded because it was on the "always treat as
                    // a game" list must stop being recorded when it is taken off that list.
                    let no_longer_forced = is_user_forced_exe(
                        &active_game_exe,
                        active_game_path.as_deref(),
                        &cfg.video.forced_game_executables,
                    ) && !is_user_forced_exe(
                        &active_game_exe,
                        active_game_path.as_deref(),
                        &new_cfg.video.forced_game_executables,
                    );
                    if sticky_game.as_ref().is_some_and(|sg| {
                        no_longer_forced
                            || is_user_ignored_exe(
                                &active_game_exe,
                                active_game_path.as_deref(),
                                &new_cfg.video.ignored_game_executables,
                            )
                            || is_privacy_blocked_window(
                                &new_cfg.privacy,
                                &active_game_exe,
                                &sg.name,
                            )
                    }) {
                        tracing::info!(
                            "Active app '{}' ({}) ignored or blocked — returning to standby",
                            active_game_name,
                            active_game_exe
                        );
                        sticky_game = None;
                        active_game_name = "Desktop".into();
                        active_game_exe = "explorer.exe".into();
                        active_game_path = None;
                        active_game_pid = 0;
                        if let Some(ref ap) = active_pipe {
                            ap.audio_mgr.set_active_game_pid(0);
                        }
                        last_game_poll = Instant::now() - Duration::from_secs(1);
                    }

                    cfg = new_cfg;
                    *config_arc.write() = cfg.clone();
                }
            }
        }
        if stop_flag.load(Ordering::Relaxed) {
            break;
        }

        // 2. Periodically detect active game (foreground + EnumWindows Z-order fallback) every 250 ms
        //    Also runs immediately on iteration 0, so a game that is already running is
        //    picked up as soon as it has qualified (see `GameQualifier`).
        if last_game_poll.elapsed().as_millis() >= 250 {
            last_game_poll = Instant::now();

            let detected = find_active_game_window(
                &cfg.privacy,
                GameLists {
                    ignored: &cfg.video.ignored_game_executables,
                    forced: &cfg.video.forced_game_executables,
                },
            );
            privacy_blanked = detected.as_ref().is_some_and(|f| f.is_privacy_blocked);

            // A window new to us has to look like a game for a moment before it is treated
            // as one. No waiting for the game we already have, nor for a program the user
            // listed as a game. The qualifier itself lets a new window of the process that
            // was the game a moment ago through (games recreate their window when the
            // display mode changes): by then `sticky_game` and `active_game_pid` are
            // already cleared, here or by the per-frame capture check, so it keeps its
            // own note of that process.
            let game_admitted = {
                let poll_at = Instant::now();
                if sticky_game.is_some() {
                    game_qualifier.note_active_game(active_game_pid, poll_at);
                }
                let likely = detected.as_ref().filter(|f| f.is_likely_game);
                let trusted = likely.is_some_and(|f| {
                    sticky_game.as_ref().is_some_and(|sg| sg.hwnd_raw == f.hwnd_raw)
                        || is_user_forced_exe(
                            &f.exe_name,
                            f.full_path.as_deref(),
                            &cfg.video.forced_game_executables,
                        )
                });
                game_qualifier.admit_confirmed(
                    likely.map(|f| (f.hwnd_raw, f.pid)),
                    trusted,
                    poll_at,
                    // The detector remembers for some seconds whether a program is a
                    // desktop program built on a UI framework. Before a new window
                    // becomes the game, that is asked afresh.
                    || {
                        likely.is_some_and(|f| {
                            !desktop_ui_framework_now(f.pid, f.full_path.as_deref())
                        })
                    },
                )
            };

            if let Some(ref f) = detected {
                if f.is_likely_game && game_admitted {
                    let gname = resolve_game_name(
                        f.pid,
                        &f.exe_name,
                        f.full_path.as_deref(),
                        &f.window_title,
                    );
                    if active_game_pid != f.pid || active_game_name != gname {
                        active_game_name = gname.clone();
                        active_game_exe = f.exe_name.clone();
                        active_game_path = f.full_path.clone();
                        last_game_name = gname.clone();
                        last_game_exe = f.exe_name.clone();
                        active_game_pid = f.pid;
                        if let Some(ref ap) = active_pipe {
                            ap.audio_mgr.set_active_game_pid(f.pid);
                            {
                                let mut tel = telemetry_arc.write();
                                tel.active_game = Some(active_game_name.clone());
                                tel.active_game_exe = Some(active_game_exe.clone());
                                tel.active_game_path = active_game_path.clone();
                            }
                            ui_notifier.notify(DaemonUiEvent::StatusChanged);
                        }
                        tracing::info!(
                            "Active game detected: '{}' ({}, PID {})",
                            active_game_name,
                            active_game_exe,
                            active_game_pid
                        );
                    }
                    sticky_game = Some(StickyGame {
                        hwnd_raw: f.hwnd_raw,
                        name: gname,
                    });

                    if cfg.video.capture_mode == CaptureMode::WgcGameWindow {
                        if let Some(ref mut ap) = active_pipe {
                            let already_attached = matches!(
                                &ap.capturer,
                                ActiveCapturer::Wgc { hwnd_raw, .. } if *hwnd_raw == f.hwnd_raw
                            );
                            if !already_attached {
                                match WgcWindowCapturer::attach(
                                    gpu.clone(),
                                    HWND(f.hwnd_raw as *mut _),
                                    cfg.video.capture_cursor,
                                    cfg.video.fps,
                                ) {
                                    Ok(wgc) => {
                                        tracing::info!(
                                            "Locked WGC Game-Window Capture onto '{}' ({}, PID {}) — survives alt-tab!",
                                            active_game_name,
                                            f.exe_name,
                                            f.pid
                                        );
                                        ap.capturer = ActiveCapturer::Wgc {
                                            cap: wgc,
                                            hwnd_raw: f.hwnd_raw,
                                        };
                                    }
                                    Err(e) => {
                                        tracing::debug!(
                                            "WGC attach skipped ({e:#}), keeping DXGI fallback for '{}'",
                                            active_game_name
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Validate sticky game lifetime
            if let Some(ref sg) = sticky_game {
                if !is_window_still_alive(sg.hwnd_raw) {
                    tracing::info!("Game window '{}' closed — returning to standby", sg.name);
                    sticky_game = None;
                    active_game_name = "Desktop".into();
                    active_game_exe = "explorer.exe".into();
                    active_game_path = None;
                    active_game_pid = 0;
                    if let Some(ref ap) = active_pipe {
                        ap.audio_mgr.set_active_game_pid(0);
                    }
                    if manual_recording && !cfg.video.allow_desktop_recording {
                        finalize_manual_recording(
                            active_pipe.as_mut(),
                            &mut gop_counter,
                            &gop_tx,
                            &dropped_gops,
                            &cfg,
                            &paths,
                            &mut manual_recording,
                            &mut manual_spill,
                            last_game_name.clone(),
                            last_game_exe.clone(),
                            &ui_notifier,
                            &mut save_workers,
                            true,
                        );
                    }
                }
            }
        }

        // 3. Game-Only Standby check: when no game is running and desktop capture isn't allowed,
        //    tear down any active capture/encode/audio pipeline and sleep at 0% GPU/NVENC/disk.
        let desktop_allowed =
            cfg.video.allow_desktop_recording || manual_recording || test_capture.is_some();

        if sticky_game.is_none() && !desktop_allowed {
            let entered_standby = active_pipe.is_some();
            if let Some(mut ap) = active_pipe.take() {
                let teardown_started = Instant::now();
                ap.audio_mgr.set_active_game_pid(0);
                if !ap.cur_video.is_empty() {
                    flush_current_gop(
                        &mut gop_counter,
                        ap.cur_gop_start_us,
                        qpc_now_us().max(ap.cur_gop_start_us + 1),
                        ap.out_w,
                        ap.out_h,
                        cfg.video.fps,
                        cfg.video.codec,
                        ap.current_epoch,
                        &ap.seq_header,
                        ap.shader_pipe.as_mut(),
                        &mut ap.cur_video,
                        &mut ap.cur_audio,
                        &mut ap.cur_markers,
                        manual_recording,
                        &mut manual_spill,
                        &gop_tx,
                        &dropped_gops,
                    );
                }
                drop(ap);
                was_halted = false;
                tracing::info!(
                    "Entered Game-Only Standby in {}ms (0% GPU capture, 0% NVENC, 0% WASAPI, 0% disk writes)",
                    teardown_started.elapsed().as_millis()
                );
            }

            {
                let gpu_vram_mb = gpu.process_video_memory_mb().unwrap_or(0.0);
                let mut tel = telemetry_arc.write();
                tel.gpu_vram_mb = gpu_vram_mb;
                tel.state = if paused {
                    RecorderState::Paused
                } else if privacy_blanked {
                    RecorderState::PrivacyBlanked
                } else {
                    RecorderState::Idle
                };
                tel.replay_enabled = true;
                tel.active_game = None;
                tel.active_game_exe = None;
                tel.active_game_path = None;
                tel.capture_mode = cfg.video.capture_mode;
                tel.width = 0;
                tel.height = 0;
                tel.fps = cfg.video.fps;
                tel.codec = cfg.video.codec;
                tel.is_hdr = false;
                tel.current_peak_nits = 0;
                tel.gpu_shader_ms = 0.0;
                tel.nvenc_encode_ms = 0.0;
                tel.active_audio_tracks = Vec::new();
                tel.audio_peak_db = -96.0;
                tel.buffered_secs = ring_snapshotter.buffered_secs();
                tel.ring_disk_mb = ring_snapshotter.disk_footprint_mb();
                tel.daemon_ram_mb = current_process_ram_mb();
                tel.dropped_frames = dropped_frames;
                tel.dropped_gops = dropped_gops.load(Ordering::Relaxed);
            }
            if entered_standby {
                ui_notifier.notify(DaemonUiEvent::StatusChanged);
            }

            match cmd_rx.recv_timeout(Duration::from_millis(250)) {
                Ok(cmd) => pending_cmd = Some(cmd),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    stop_flag.store(true, Ordering::Relaxed);
                }
            }
            continue;
        }

        // 4. Ensure ActivePipeline is spun up when a game is running or desktop capture is allowed
        if active_pipe.is_none() {
            match ActivePipeline::start(&gpu, &cfg, sticky_game.as_ref(), active_game_pid) {
                Ok(ap) => {
                    if sticky_game.is_none() && cfg.video.allow_desktop_recording {
                        last_game_name = "Desktop".into();
                        last_game_exe = "explorer.exe".into();
                    }
                    {
                        let mut tel = telemetry_arc.write();
                        tel.state = if manual_recording {
                            RecorderState::ManualRecording
                        } else {
                            RecorderState::Buffering
                        };
                        tel.replay_enabled = true;
                        tel.active_game = Some(active_game_name.clone());
                        tel.active_game_exe = Some(active_game_exe.clone());
                        tel.active_game_path = active_game_path.clone();
                        tel.capture_mode = ap.capturer.mode();
                        tel.width = ap.out_w;
                        tel.height = ap.out_h;
                        tel.fps = cfg.video.fps;
                        tel.codec = cfg.video.codec;
                        tel.is_hdr = ap.current_epoch.is_hdr();
                        tel.sdr_white_level_nits = sdr_white_for_epoch(ap.current_epoch);
                        tel.active_audio_tracks = ap.audio_mgr.track_names().to_vec();
                        tel.audio_peak_db = ap.audio_mgr.active_peak_db();
                    }
                    active_pipe = Some(ap);
                    pipeline_start_failures = 0;
                    ui_notifier.notify(DaemonUiEvent::StatusChanged);
                }
                Err(e) => {
                    pipeline_start_failures += 1;
                    tracing::warn!(
                        "Failed to start active capture pipeline (attempt {pipeline_start_failures}): {e:#}"
                    );
                    // The D3D11 device can be removed while we idle in Game-Only Standby (driver
                    // update, GPU reset, sleep/resume). Nothing touches the device in standby, so
                    // the loss went unnoticed and every later start failed on the dead device
                    // forever. Recreate it when it reports lost, and periodically as a fallback.
                    if gpu.is_device_lost() || pipeline_start_failures % 20 == 0 {
                        match GpuDeviceContext::create_nvidia() {
                            Ok(new_gpu) => {
                                tracing::info!("Recreated D3D11 device after capture start failure");
                                gpu = new_gpu;
                            }
                            Err(ge) => tracing::warn!("Waiting for GPU recovery: {ge:#}"),
                        }
                    }
                    // ~3 s of consecutive failures: tell the user instead of failing silently.
                    if pipeline_start_failures == 12 {
                        ui_notifier.notify(DaemonUiEvent::PipelineError {
                            message: format!(
                                "Recording can't start: {e:#}. LumaClip keeps retrying in the background."
                            ),
                        });
                    }
                    if let Some(ref tc) = test_capture {
                        if Instant::now() >= tc.deadline {
                            let tc = test_capture.take().unwrap();
                            let _ = tc.reply.send(Err(anyhow!(
                                "Test clip capture failed to start GPU pipeline: {e:#}"
                            )));
                        }
                    }
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
            }
        }

        let ap = active_pipe.as_mut().expect("active_pipe initialized above");

        // Handle deferred GPU rebuild after DEVICE_REMOVED / DEVICE_RESET
        if ap.needs_gpu_rebuild {
            ap.encoder = None;
            ap.shader_pipe = None;
            std::thread::sleep(Duration::from_millis(250));
            match rebuild_gpu_stack(&cfg, sticky_game.as_ref(), ap.out_w, ap.out_h) {
                Ok((
                    new_gpu,
                    new_cap,
                    new_sp,
                    new_enc,
                    new_seq,
                    new_w,
                    new_h,
                    new_p010,
                    new_ep,
                    new_px,
                    new_params,
                )) => {
                    gpu = new_gpu;
                    ap.capturer = new_cap;
                    ap.shader_pipe = Some(new_sp);
                    ap.encoder = Some(new_enc);
                    ap.seq_header = new_seq;
                    ap.out_w = new_w;
                    ap.out_h = new_h;
                    ap.use_p010 = new_p010;
                    ap.current_epoch = new_ep;
                    ap.current_pixel_format = new_px;
                    ap.encode_params = new_params;
                    ap.needs_gpu_rebuild = false;
                    ap.converted_serial = None;
                    ap.hist_owed = false;
                    ap.cur_video.clear();
                    ap.cur_audio.clear();
                    ap.cur_markers.clear();
                }
                Err(e) => {
                    tracing::warn!("Waiting for GPU recovery: {e:#}");
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
            }
        }

        // Validate WGC window handle if still attached
        if let ActiveCapturer::Wgc { hwnd_raw, .. } = ap.capturer {
            if !is_window_still_alive(hwnd_raw) {
                if !cfg.video.allow_desktop_recording && test_capture.is_none() {
                    tracing::info!(
                        "WGC game window closed — returning immediately to Game-Only Standby"
                    );
                    sticky_game = None;
                    active_game_name = "Desktop".into();
                    active_game_exe = "explorer.exe".into();
                    active_game_path = None;
                    active_game_pid = 0;
                    ap.audio_mgr.set_active_game_pid(0);
                    if manual_recording {
                        finalize_manual_recording(
                            active_pipe.as_mut(),
                            &mut gop_counter,
                            &gop_tx,
                            &dropped_gops,
                            &cfg,
                            &paths,
                            &mut manual_recording,
                            &mut manual_spill,
                            last_game_name.clone(),
                            last_game_exe.clone(),
                            &ui_notifier,
                            &mut save_workers,
                            true,
                        );
                    }
                    if let Some(mut ap_owned) = active_pipe.take() {
                        if !ap_owned.cur_video.is_empty() {
                            flush_current_gop(
                                &mut gop_counter,
                                ap_owned.cur_gop_start_us,
                                qpc_now_us().max(ap_owned.cur_gop_start_us + 1),
                                ap_owned.out_w,
                                ap_owned.out_h,
                                cfg.video.fps,
                                cfg.video.codec,
                                ap_owned.current_epoch,
                                &ap_owned.seq_header,
                                ap_owned.shader_pipe.as_mut(),
                                &mut ap_owned.cur_video,
                                &mut ap_owned.cur_audio,
                                &mut ap_owned.cur_markers,
                                false,
                                &mut manual_spill,
                                &gop_tx,
                                &dropped_gops,
                            );
                        }
                        drop(ap_owned);
                    }
                    was_halted = false;
                    last_game_poll = Instant::now() - Duration::from_secs(1);
                    continue;
                }

                tracing::info!(
                    "WGC game window closed — falling back to DXGI monitor capture"
                );
                if sticky_game
                    .as_ref()
                    .is_some_and(|sg| sg.hwnd_raw == hwnd_raw)
                {
                    sticky_game = None;
                    active_game_name = "Desktop".into();
                    active_game_exe = "explorer.exe".into();
                    active_game_path = None;
                    active_game_pid = 0;
                    ap.audio_mgr.set_active_game_pid(0);
                }
                if let Ok(dxgi) = DxgiOutputCapturer::new(gpu.clone(), cfg.video.monitor_index, cfg.video.capture_cursor) {
                    ap.capturer = ActiveCapturer::Dxgi(dxgi);
                }
            }
        }

        if privacy_blanked && !paused {
            telemetry_arc.write().state = RecorderState::PrivacyBlanked;
        }

        // 5. Wait for exact CFR frame tick (eliminates VRR/G-Sync stutter)
        let frame_pts_us = ap.pacer.wait_next_frame();

        if paused || privacy_blanked {
            // Drain & DISCARD all audio while paused or privacy-blanked!
            while ap.audio_rx.try_recv().is_ok() {}
            if !was_halted || !ap.cur_video.is_empty() || !ap.cur_audio.is_empty() {
                ap.cur_video.clear();
                ap.cur_audio.clear();
                ap.cur_markers.clear();
                if let Some(ref mut sp) = ap.shader_pipe {
                    sp.clear_histogram();
                }
                ap.cur_gop_start_us = frame_pts_us;
                was_halted = true;
            }
            if let Some(ref tc) = test_capture {
                if Instant::now() >= tc.deadline {
                    let tc = test_capture.take().unwrap();
                    let _ = tc.reply.send(Err(anyhow!(
                        "Test clip capture timed out while capture was paused or privacy-blanked"
                    )));
                }
            }
            if last_paused_tel_update.elapsed().as_millis() >= 200 {
                last_paused_tel_update = Instant::now();
                let gpu_vram_mb = gpu.process_video_memory_mb().unwrap_or(0.0);
                let mut tel = telemetry_arc.write();
                tel.gpu_vram_mb = gpu_vram_mb;
                tel.state = if privacy_blanked {
                    RecorderState::PrivacyBlanked
                } else {
                    RecorderState::Paused
                };
                tel.replay_enabled = true;
                tel.active_game = Some(active_game_name.clone());
                tel.active_game_exe = Some(active_game_exe.clone());
                tel.active_game_path = active_game_path.clone();
                tel.buffered_secs = ring_snapshotter.buffered_secs();
                tel.daemon_ram_mb = current_process_ram_mb();
                tel.ring_disk_mb = ring_snapshotter.disk_footprint_mb();
                tel.dropped_gops = dropped_gops.load(Ordering::Relaxed);
                tel.audio_peak_db = -96.0;
            }
            continue;
        }

        if was_halted {
            was_halted = false;
            ap.cur_gop_start_us = frame_pts_us;
        }

        // 6. Acquire latest VRAM surface (zero CPU readback!)
        let src_tex = match ap.capturer.acquire_latest_texture() {
            Ok(Some(tex)) => tex,
            Ok(None) => {
                if ap.first_video_pts_us.is_none() {
                    while ap.audio_rx.try_recv().is_ok() {}
                }
                if let Some(ref tc) = test_capture {
                    if Instant::now() >= tc.deadline {
                        let tc = test_capture.take().unwrap();
                        let _ = tc.reply.send(Err(anyhow!(
                            "Test clip capture timed out waiting for capture frames"
                        )));
                    }
                }
                continue;
            }
            Err(e) => {
                dropped_frames += 1;
                let removed = unsafe { gpu.device.GetDeviceRemovedReason() };
                if removed.is_err() {
                    tracing::error!(
                        "D3D11 device removed/reset ({removed:?}) during capture: {e:#}"
                    );
                    ap.needs_gpu_rebuild = true;
                } else if matches!(
                    ap.capturer,
                    ActiveCapturer::Wgc { hwnd_raw, .. } if !is_window_still_alive(hwnd_raw)
                ) && !cfg.video.allow_desktop_recording
                    && test_capture.is_none()
                {
                    tracing::info!(
                        "WGC acquire ended because game window closed — returning immediately to Game-Only Standby"
                    );
                    sticky_game = None;
                    active_game_name = "Desktop".into();
                    active_game_exe = "explorer.exe".into();
                    active_game_path = None;
                    active_game_pid = 0;
                    ap.audio_mgr.set_active_game_pid(0);
                    if manual_recording {
                        finalize_manual_recording(
                            active_pipe.as_mut(),
                            &mut gop_counter,
                            &gop_tx,
                            &dropped_gops,
                            &cfg,
                            &paths,
                            &mut manual_recording,
                            &mut manual_spill,
                            last_game_name.clone(),
                            last_game_exe.clone(),
                            &ui_notifier,
                            &mut save_workers,
                            true,
                        );
                    }
                    if let Some(mut ap_owned) = active_pipe.take() {
                        if !ap_owned.cur_video.is_empty() {
                            flush_current_gop(
                                &mut gop_counter,
                                ap_owned.cur_gop_start_us,
                                qpc_now_us().max(ap_owned.cur_gop_start_us + 1),
                                ap_owned.out_w,
                                ap_owned.out_h,
                                cfg.video.fps,
                                cfg.video.codec,
                                ap_owned.current_epoch,
                                &ap_owned.seq_header,
                                ap_owned.shader_pipe.as_mut(),
                                &mut ap_owned.cur_video,
                                &mut ap_owned.cur_audio,
                                &mut ap_owned.cur_markers,
                                false,
                                &mut manual_spill,
                                &gop_tx,
                                &dropped_gops,
                            );
                        }
                        drop(ap_owned);
                    }
                    was_halted = false;
                    last_game_poll = Instant::now() - Duration::from_secs(1);
                    continue;
                } else if matches!(ap.capturer, ActiveCapturer::Wgc { .. }) {
                    tracing::warn!(
                        "WGC acquire failed ({e:#}) — falling back to DXGI monitor capture"
                    );
                    if let Ok(dxgi) = DxgiOutputCapturer::new(gpu.clone(), cfg.video.monitor_index, cfg.video.capture_cursor)
                    {
                        ap.capturer = ActiveCapturer::Dxgi(dxgi);
                    }
                } else {
                    tracing::debug!("DXGI acquire texture warning: {e:#}");
                    if let ActiveCapturer::Dxgi(ref mut dxgi) = ap.capturer {
                        let _ = dxgi.recreate_duplication();
                    }
                }
                continue;
            }
        };

        // 7. Check for SDR <-> HDR hot-switch (epoch or pixel format) or resolution change
        let new_epoch = ap.capturer.color_epoch();
        let new_px_fmt = ap.capturer.pixel_format();
        let (sw, sh) = ap.capturer.dimensions();
        let (target_w, target_h) = cfg.video.resolution.resolve_dimensions(sw, sh);
        let target_p010 = new_epoch.is_hdr() || cfg.video.ten_bit_sdr;

        // A screenshot takes this frame as it was captured: full size, before it is scaled
        // and converted for the video. Only the copy is queued here; nothing waits.
        if let Some(req) = shot_request.take() {
            match PendingFrameGrab::begin(&gpu, &src_tex, sw, sh) {
                // A display switching out of HDR delivers a few float frames that are still
                // composed for HDR. The video skips them; so does the screenshot, which
                // waits for the next frame (or gives up after the usual time).
                Ok(grab)
                    if grab.format() == lumaclip_core::RawPixelFormat::RgbaF16
                        && !new_epoch.is_hdr() =>
                {
                    shot_request = Some(req);
                }
                Ok(grab) => {
                    shot_in_flight = Some(ScreenshotInFlight {
                        grab,
                        meta: ScreenshotMeta {
                            captured_in_hdr: new_epoch.is_hdr(),
                            sdr_white_nits: match new_epoch {
                                ColorSpaceEpoch::HdrRec2020Pq {
                                    sdr_white_level_nits,
                                    ..
                                } => Some(sdr_white_level_nits),
                                ColorSpaceEpoch::SdrRec709 => None,
                            },
                            game_name: active_game_name.clone(),
                            game_exe: active_game_exe.clone(),
                        },
                        reply: req.reply,
                    });
                }
                Err(e) => fail_screenshot(req.reply, &ui_notifier, &format!("{e:#}")),
            }
        }

        let need_reconfig = ap.encoder.is_none()
            || new_epoch != ap.current_epoch
            || new_px_fmt != ap.current_pixel_format
            || target_w != ap.out_w
            || target_h != ap.out_h
            || target_p010 != ap.use_p010;

        // After repeated encoder failures, wait before building yet another NVENC session
        // instead of opening and destroying one on every frame tick.
        if ap.encoder.is_none() && Instant::now() < encoder_retry_at {
            dropped_frames += 1;
            continue;
        }

        if need_reconfig {
            tracing::info!(
                "Hot-reconfiguring pipeline: {}x{} ({:?}, {}) -> {}x{} ({:?}, {})",
                ap.out_w,
                ap.out_h,
                ap.current_pixel_format,
                if ap.current_epoch.is_hdr() { "HDR" } else { "SDR" },
                target_w,
                target_h,
                new_px_fmt,
                if new_epoch.is_hdr() { "HDR" } else { "SDR" },
            );

            // Seal & flush any completed/partial GOP under the OLD epoch before tearing down NVENC!
            if !ap.cur_video.is_empty() {
                flush_current_gop(
                    &mut gop_counter,
                    ap.cur_gop_start_us,
                    frame_pts_us,
                    ap.out_w,
                    ap.out_h,
                    cfg.video.fps,
                    cfg.video.codec,
                    ap.current_epoch,
                    &ap.seq_header,
                    ap.shader_pipe.as_mut(),
                    &mut ap.cur_video,
                    &mut ap.cur_audio,
                    &mut ap.cur_markers,
                    manual_recording,
                    &mut manual_spill,
                    &gop_tx,
                    &dropped_gops,
                );
            }
            ap.cur_gop_start_us = frame_pts_us;
            // Whatever was converted was made for the old size or colour space.
            ap.converted_serial = None;
            ap.hist_owed = false;

            // Drop encoder BEFORE reallocating shader_pipe pool textures!
            ap.encoder = None;
            let sp = match ap.shader_pipe.as_mut() {
                Some(sp) => sp,
                None => {
                    ap.needs_gpu_rebuild = true;
                    continue;
                }
            };
            if let Err(e) = sp.reconfigure(target_w, target_h, target_p010) {
                tracing::warn!("Shader reconfigure failed ({e:#}); retrying");
                if unsafe { gpu.device.GetDeviceRemovedReason() }.is_err() {
                    ap.needs_gpu_rebuild = true;
                }
                dropped_frames += 1;
                continue;
            }

            let new_params = cfg.video.resolve_encode_params(target_w, target_h);
            match NvencEncoder::new(
                &gpu.device,
                &sp.pool_textures(),
                NvencSessionConfig {
                    width: target_w,
                    height: target_h,
                    fps: cfg.video.fps,
                    codec: cfg.video.codec,
                    input_format: sp.output_format(),
                    color_epoch: new_epoch,
                    rate_control: new_params,
                },
            ) {
                Ok(enc) => {
                    ap.seq_header = enc.sequence_params().unwrap_or_default();
                    ap.encoder = Some(enc);
                    ap.out_w = target_w;
                    ap.out_h = target_h;
                    ap.use_p010 = target_p010;
                    ap.current_epoch = new_epoch;
                    ap.current_pixel_format = new_px_fmt;
                    ap.encode_params = new_params;

                    // Update telemetry HDR/SDR status immediately on transition
                    let mut tel = telemetry_arc.write();
                    tel.width = ap.out_w;
                    tel.height = ap.out_h;
                    tel.is_hdr = ap.current_epoch.is_hdr();
                    tel.sdr_white_level_nits = sdr_white_for_epoch(ap.current_epoch);
                    if !ap.current_epoch.is_hdr() {
                        tel.current_peak_nits = 0;
                    }
                    tel.replay_enabled = true;
                }
                Err(e) => {
                    tracing::warn!("NVENC reconfigure failed ({e:#}); retrying");
                    if unsafe { gpu.device.GetDeviceRemovedReason() }.is_err() {
                        ap.needs_gpu_rebuild = true;
                    }
                    note_encoder_failure(
                        &mut encoder_failures,
                        &mut encoder_retry_at,
                        &ui_notifier,
                        &format!("{e:#}"),
                    );
                    dropped_frames += 1;
                    continue;
                }
            }
        }

        // Drain audio packets arriving up to this frame (discarding pre-first-frame audio)
        while let Ok(pkt_audio) = ap.audio_rx.try_recv() {
            let Some(v0) = ap.first_video_pts_us else {
                continue;
            };
            if pkt_audio.pts_us + pkt_audio.duration_us <= v0 - 42_667 {
                continue;
            }
            if cfg.audio.auto_highlight_audio_spikes
                && pkt_audio.rms_db >= cfg.audio.spike_threshold_db
                && frame_pts_us - last_spike_us > 10_000_000
            {
                last_spike_us = frame_pts_us;
                ap.cur_markers.push(HighlightMarker {
                    id: Uuid::new_v4().to_string(),
                    timestamp_ms: (pkt_audio.pts_us / 1000).max(0) as u64,
                    kind: MarkerKind::AutoAudioSpike,
                    label: Some(format!("{} Spike", pkt_audio.track_name)),
                });
            }
            ap.cur_audio.push(StoredAudioPacket {
                track_index: pkt_audio.track_index,
                track_name: pkt_audio.track_name.as_ref().to_owned(),
                data: pkt_audio.data,
                pts_us: pkt_audio.pts_us,
                duration_us: pkt_audio.duration_us,
            });
        }

        // 8. Flush completed 3-second GOP k (and drain its HDR histogram) BEFORE converting GOP k+1's IDR!
        let sp = match ap.shader_pipe.as_mut() {
            Some(sp) => sp,
            None => {
                ap.needs_gpu_rebuild = true;
                continue;
            }
        };

        let target_gop_frames =
            (cfg.video.fps.max(1) as usize).saturating_mul(DEFAULT_GOP_SECS as usize);
        let mut flushed_gop_stats: Option<HdrLightStats> = None;
        // Frames stopped arriving for a while (desktop duplication is unavailable on the
        // lock screen and during UAC prompts) and are back. End the open GOP where the
        // picture stopped, so the muxer cuts the outage out like any other pause instead of
        // holding a frozen frame; what was heard meanwhile goes with it.
        let gap_seal_end_us = ap
            .cur_video
            .last()
            .and_then(|last| capture_gap_seal_end(last.pts_us, last.duration_us, frame_pts_us));
        if let Some(end_us) = gap_seal_end_us {
            ap.cur_audio.retain(|a| a.pts_us < end_us);
            ap.cur_markers.retain(|m| (m.timestamp_ms as i64) * 1000 < end_us);
        }
        if ap.cur_video.len() >= target_gop_frames || gap_seal_end_us.is_some() {
            let hdr_stats = flush_current_gop(
                &mut gop_counter,
                ap.cur_gop_start_us,
                gap_seal_end_us.unwrap_or(frame_pts_us),
                ap.out_w,
                ap.out_h,
                cfg.video.fps,
                cfg.video.codec,
                ap.current_epoch,
                &ap.seq_header,
                Some(sp),
                &mut ap.cur_video,
                &mut ap.cur_audio,
                &mut ap.cur_markers,
                manual_recording,
                &mut manual_spill,
                &gop_tx,
                &dropped_gops,
            );
            ap.cur_gop_start_us = frame_pts_us;
            flushed_gop_stats = Some(hdr_stats);
        }

        if flushed_gop_stats.is_some() || last_tel_update.elapsed() >= Duration::from_secs(1) {
            last_tel_update = Instant::now();
            // Update telemetry once per second (minimal lock contention)
            let gpu_vram_mb = gpu.process_video_memory_mb().unwrap_or(0.0);
            let mut tel = telemetry_arc.write();
            tel.gpu_vram_mb = gpu_vram_mb;
            tel.repeated_frames = repeated_frames;
            tel.state = if manual_recording {
                RecorderState::ManualRecording
            } else {
                RecorderState::Buffering
            };
            tel.replay_enabled = true;
            tel.active_game = Some(active_game_name.clone());
            tel.active_game_exe = Some(active_game_exe.clone());
            tel.active_game_path = active_game_path.clone();
            tel.capture_mode = ap.capturer.mode();
            tel.width = ap.out_w;
            tel.height = ap.out_h;
            tel.fps = cfg.video.fps;
            tel.codec = cfg.video.codec;
            tel.is_hdr = ap.current_epoch.is_hdr();
            if let Some(hdr_stats) = flushed_gop_stats {
                tel.current_peak_nits = hdr_stats.max_cll;
            }
            tel.sdr_white_level_nits = sdr_white_for_epoch(ap.current_epoch);
            tel.dropped_frames = dropped_frames;
            tel.dropped_gops = dropped_gops.load(Ordering::Relaxed);
            tel.buffered_secs = ring_snapshotter.buffered_secs();
            tel.daemon_ram_mb = current_process_ram_mb();
            tel.ring_disk_mb = ring_snapshotter.disk_footprint_mb();
            tel.active_audio_tracks = ap.audio_mgr.track_names().to_vec();
            tel.audio_peak_db = ap.audio_mgr.active_peak_db();
        }

        // Check if an active CaptureTestClip request has accumulated its target frames (or hit deadline)
        let test_done = test_capture.as_ref().is_some_and(|tc| {
            tc.encoded_frames >= tc.target_frames || Instant::now() >= tc.deadline
        });
        if test_done {
            if let Some(tc) = test_capture.take() {
                if !ap.cur_video.is_empty() {
                    flush_current_gop(
                        &mut gop_counter,
                        ap.cur_gop_start_us,
                        frame_pts_us.max(ap.cur_gop_start_us + 1),
                        ap.out_w,
                        ap.out_h,
                        cfg.video.fps,
                        cfg.video.codec,
                        ap.current_epoch,
                        &ap.seq_header,
                        ap.shader_pipe.as_mut(),
                        &mut ap.cur_video,
                        &mut ap.cur_audio,
                        &mut ap.cur_markers,
                        manual_recording,
                        &mut manual_spill,
                        &gop_tx,
                        &dropped_gops,
                    );
                    ap.cur_gop_start_us = frame_pts_us;
                }

                if tc.encoded_frames == 0 {
                    let _ = tc.reply.send(Err(anyhow!(
                        "Test clip capture timed out after 15s waiting for frames"
                    )));
                } else {
                    let wait_until = Instant::now() + Duration::from_millis(500);
                    while (!gop_tx.is_empty() || ring_snapshotter.buffered_secs() == 0)
                        && Instant::now() < wait_until
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    // Allow ring I/O thread a brief moment to complete the last in-flight write
                    std::thread::sleep(Duration::from_millis(20));

                    let (save_game, save_exe) = if sticky_game.is_some() {
                        (active_game_name.clone(), active_game_exe.clone())
                    } else {
                        ("Desktop".to_string(), "explorer.exe".to_string())
                    };
                    let ticket = ui_notifier.begin_save(SaveKind::Replay, &save_game);
                    let handle = spawn_replay_save_job(
                        ring_snapshotter.clone(),
                        None,
                        tc.target_secs,
                        save_game,
                        save_exe,
                        cfg.clone(),
                        paths.clone(),
                        false,
                        ui_notifier.clone(),
                        Some(tc.reply),
                        ticket,
                    );
                    if let Some(h) = handle {
                        save_workers.push(h);
                    }
                }
                continue;
            }
        }

        // 9. Convert the captured picture for the encoder with the HLSL compute shader
        //    (scRGB/PQ/SDR -> P010/NV12 + Lanczos-2 + Nit Histogram) -- unless it is the
        //    picture that was converted last. A game running below the recording's frame
        //    rate shows every picture for several ticks; converting it again would be a
        //    full-screen pass on the part of the GPU the game renders with, for a frame
        //    that is already in the pool. The encoder still gets a frame on every tick, so
        //    the recording keeps its constant frame rate; a repeat costs it next to nothing.
        //    The first frame of a GOP is always converted: every rebuild of the encoder or
        //    the pool starts a new GOP, so nothing made for another size or colour space
        //    is ever encoded again, and every GOP gets its brightness histogram.
        let sp = match ap.shader_pipe.as_mut() {
            Some(sp) => sp,
            None => {
                ap.needs_gpu_rebuild = true;
                continue;
            }
        };
        let frame_serial = ap.capturer.frame_serial();
        let hist_due = (ap.cur_video.len() % 4) == 0 || ap.hist_owed;
        let reuse_slot = slot_to_encode_again(
            ap.cur_video.is_empty(),
            ap.converted_serial,
            frame_serial,
            sp.last_converted_slot(),
        );
        let (slot_index, shader_time_ms) = match reuse_slot {
            Some(slot) => {
                // The histogram sample that was due waits for the next new picture.
                ap.hist_owed = hist_due;
                repeated_frames += 1;
                (slot, None)
            }
            None => match sp.convert(&src_tex, ap.current_epoch.is_hdr(), hist_due) {
                Ok(c) => {
                    ap.converted_serial = Some(frame_serial);
                    ap.hist_owed = false;
                    (c.slot_index, Some(c.shader_time_ms))
                }
                Err(e) => {
                    tracing::debug!("Shader convert warning: {e:#}");
                    if unsafe { gpu.device.GetDeviceRemovedReason() }.is_err() {
                        ap.needs_gpu_rebuild = true;
                    }
                    dropped_frames += 1;
                    continue;
                }
            },
        };

        // 10. Encode pre-registered VRAM texture directly on RTX NVENC silicon
        let force_idr = ap.cur_video.is_empty();
        let enc = ap.encoder.as_mut().expect("encoder checked above");
        let pkt = match enc.encode_pool_slot(slot_index, frame_pts_us, force_idr) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("NVENC encode error: {e:#}");
                if unsafe { gpu.device.GetDeviceRemovedReason() }.is_err() {
                    ap.needs_gpu_rebuild = true;
                } else {
                    ap.encoder = None;
                    note_encoder_failure(
                        &mut encoder_failures,
                        &mut encoder_retry_at,
                        &ui_notifier,
                        &format!("{e:#}"),
                    );
                }
                dropped_frames += 1;
                continue;
            }
        };
        encoder_failures = 0;

        if ap.first_video_pts_us.is_none() {
            ap.first_video_pts_us = Some(frame_pts_us);
        }

        if ap.cur_video.is_empty() {
            ap.cur_gop_start_us = frame_pts_us;
        }
        {
            let mut tel = telemetry_arc.write();
            // On a repeated frame nothing was converted: the last conversion's time stays.
            if let Some(ms) = shader_time_ms {
                tel.gpu_shader_ms = ms;
            }
            tel.nvenc_encode_ms = pkt.encode_time_ms;
            tel.audio_peak_db = ap.audio_mgr.active_peak_db();
            if tel.state == RecorderState::Idle {
                tel.state = if manual_recording {
                    RecorderState::ManualRecording
                } else {
                    RecorderState::Buffering
                };
                tel.replay_enabled = true;
                tel.width = ap.out_w;
                tel.height = ap.out_h;
                tel.fps = cfg.video.fps;
                tel.codec = cfg.video.codec;
                tel.is_hdr = ap.current_epoch.is_hdr();
                tel.sdr_white_level_nits = sdr_white_for_epoch(ap.current_epoch);
                tel.capture_mode = ap.capturer.mode();
                tel.active_game = Some(active_game_name.clone());
                tel.active_game_exe = Some(active_game_exe.clone());
                tel.active_game_path = active_game_path.clone();
                tel.active_audio_tracks = ap.audio_mgr.track_names().to_vec();
            }
        }

        ap.cur_video.push(StoredVideoPacket {
            data: pkt.data,
            pts_us: pkt.pts_us,
            duration_us: pkt.duration_us,
            is_keyframe: pkt.is_keyframe,
        });
        if let Some(ref mut tc) = test_capture {
            tc.encoded_frames = tc.encoded_frames.saturating_add(1);
        }
    }

    if let Some(tc) = test_capture.take() {
        let _ = tc.reply.send(Err(anyhow!(
            "Capture pipeline shut down before test clip completed"
        )));
    }

    // Flush active manual recording cleanly on shutdown so no footage is lost!
    if manual_recording {
        let (save_game, save_exe) = if sticky_game.is_some() {
            (active_game_name.clone(), active_game_exe.clone())
        } else if !cfg.video.allow_desktop_recording {
            (last_game_name.clone(), last_game_exe.clone())
        } else {
            ("Desktop".to_string(), "explorer.exe".to_string())
        };
        finalize_manual_recording(
            active_pipe.as_mut(),
            &mut gop_counter,
            &gop_tx,
            &dropped_gops,
            &cfg,
            &paths,
            &mut manual_recording,
            &mut manual_spill,
            save_game,
            save_exe,
            &ui_notifier,
            &mut save_workers,
            false,
        );
    }

    drop(active_pipe);
    drop(gop_tx);
    if let Some(h) = io_thread.take() {
        let _ = h.join();
    }
    for h in save_workers.drain(..) {
        let _ = h.join();
    }
    Ok(())
}

fn can_start_manual_recording(has_sticky_game: bool, allow_desktop_recording: bool) -> bool {
    has_sticky_game || allow_desktop_recording
}

#[allow(clippy::too_many_arguments)]
fn finalize_manual_recording(
    active_pipe: Option<&mut ActivePipeline>,
    gop_counter: &mut u64,
    gop_tx: &Sender<GopChunk>,
    dropped_gops: &Arc<AtomicU64>,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    manual_recording: &mut bool,
    manual_spill: &mut Option<GopSpillFile>,
    save_game_name: String,
    save_game_exe: String,
    ui_notifier: &UiNotifier,
    save_workers: &mut Vec<JoinHandle<()>>,
    notify_toggle_off: bool,
) {
    *manual_recording = false;
    if notify_toggle_off {
        ui_notifier.notify(DaemonUiEvent::ManualRecordToggled { recording: false });
    }
    if let Some(ap) = active_pipe {
        if !ap.cur_video.is_empty() {
            let hdr_stats = if ap.current_epoch.is_hdr() {
                ap.shader_pipe
                    .as_mut()
                    .and_then(|sp| sp.drain_hdr_light_stats().ok())
                    .unwrap_or_default()
            } else {
                HdrLightStats::default()
            };
            let partial_end_us = qpc_now_us().max(ap.cur_gop_start_us + 1);
            let partial_gop = GopChunk {
                gop_id: *gop_counter,
                start_pts_us: ap.cur_gop_start_us,
                end_pts_us: partial_end_us,
                width: ap.out_w,
                height: ap.out_h,
                fps: cfg.video.fps,
                codec: cfg.video.codec,
                color_epoch: ap.current_epoch,
                hdr_stats,
                sequence_header: ap.seq_header.clone(),
                video_packets: std::mem::take(&mut ap.cur_video),
                audio_packets: std::mem::take(&mut ap.cur_audio),
                markers: std::mem::take(&mut ap.cur_markers),
            };
            *gop_counter += 1;
            ap.cur_gop_start_us = partial_end_us;
            if let Some(ref mut spill) = manual_spill {
                if let Err(e) = spill.push_gop(&partial_gop) {
                    tracing::warn!("Failed to push partial GOP to manual spill: {e:#}");
                }
            }
            // The replay ring needs this GOP too: without it the ring has a gap here and
            // Save Replay can no longer reach anything buffered before the recording stopped.
            if gop_tx.try_send(partial_gop).is_err() {
                dropped_gops.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    if let Some(mut spill) = manual_spill.take() {
        let _ = spill.flush();
        let gop_count = spill.len();
        let spill_path = spill.path().to_path_buf();
        drop(spill);
        if gop_count > 0 {
            if let Some(h) = spawn_manual_save_job(
                spill_path,
                gop_count,
                save_game_name,
                save_game_exe,
                cfg.clone(),
                paths.clone(),
                ui_notifier.clone(),
            ) {
                save_workers.push(h);
            }
        } else {
            let _ = std::fs::remove_file(&spill_path);
        }
    }
}

/// The pool slot to hand to the encoder again on this tick, or `None` when the captured
/// picture has to be converted first.
///
/// A slot is encoded again only when all of this holds: the tick is not the first frame of
/// a GOP (`first_frame_of_gop`), the capturer reports the very picture that was converted
/// last (`frame_serial` equals `converted_serial`), and the pool still holds that
/// conversion (`last_converted_slot`, which a rebuilt pool no longer does).
fn slot_to_encode_again(
    first_frame_of_gop: bool,
    converted_serial: Option<u64>,
    frame_serial: u64,
    last_converted_slot: Option<usize>,
) -> Option<usize> {
    if first_frame_of_gop || converted_serial != Some(frame_serial) {
        return None;
    }
    last_converted_slot
}

#[allow(clippy::too_many_arguments)]
fn flush_current_gop(
    gop_counter: &mut u64,
    start_pts_us: i64,
    end_pts_us: i64,
    width: u32,
    height: u32,
    fps: u32,
    codec: lumaclip_core::VideoCodec,
    color_epoch: ColorSpaceEpoch,
    seq_header: &[u8],
    shader_pipe: Option<&mut ColorConvertPipeline>,
    cur_video: &mut Vec<StoredVideoPacket>,
    cur_audio: &mut Vec<StoredAudioPacket>,
    cur_markers: &mut Vec<HighlightMarker>,
    manual_recording: bool,
    manual_spill: &mut Option<GopSpillFile>,
    gop_tx: &Sender<GopChunk>,
    dropped_gops: &Arc<AtomicU64>,
) -> HdrLightStats {
    let hdr_stats = if color_epoch.is_hdr() {
        shader_pipe
            .and_then(|sp| sp.drain_hdr_light_stats().ok())
            .unwrap_or_default()
    } else {
        HdrLightStats::default()
    };

    let gop = GopChunk {
        gop_id: *gop_counter,
        start_pts_us,
        end_pts_us: end_pts_us.max(start_pts_us + 1),
        width,
        height,
        fps,
        codec,
        color_epoch,
        hdr_stats,
        sequence_header: seq_header.to_vec(),
        video_packets: std::mem::take(cur_video),
        audio_packets: std::mem::take(cur_audio),
        markers: std::mem::take(cur_markers),
    };
    *gop_counter += 1;

    if manual_recording {
        if let Some(ref mut spill) = manual_spill {
            if let Err(e) = spill.push_gop(&gop) {
                tracing::error!("Failed to spill manual GOP to disk: {e:#}");
            }
        }
    }

    if gop_tx.try_send(gop).is_err() {
        let total_dropped = dropped_gops.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::warn!(
            "Ring I/O channel full — dropped GOP (total dropped_gops={total_dropped})"
        );
    }

    hdr_stats
}

#[allow(clippy::type_complexity)]
fn rebuild_gpu_stack(
    cfg: &AppConfig,
    sticky_game: Option<&StickyGame>,
    prev_w: u32,
    prev_h: u32,
) -> Result<(
    GpuDeviceContext,
    ActiveCapturer,
    ColorConvertPipeline,
    NvencEncoder,
    Vec<u8>,
    u32,
    u32,
    bool,
    ColorSpaceEpoch,
    CapturePixelFormat,
    lumaclip_core::ResolvedEncodeParams,
)> {
    let gpu = GpuDeviceContext::create_nvidia()?;
    let capturer = if let Some(sg) = sticky_game {
        if cfg.video.capture_mode == CaptureMode::WgcGameWindow {
            match WgcWindowCapturer::attach(
                gpu.clone(),
                HWND(sg.hwnd_raw as *mut _),
                cfg.video.capture_cursor,
                cfg.video.fps,
            ) {
                Ok(wgc) => ActiveCapturer::Wgc {
                    cap: wgc,
                    hwnd_raw: sg.hwnd_raw,
                },
                Err(_) => ActiveCapturer::Dxgi(DxgiOutputCapturer::new(
                    gpu.clone(),
                    cfg.video.monitor_index,
                    cfg.video.capture_cursor,
                )?),
            }
        } else {
            ActiveCapturer::Dxgi(DxgiOutputCapturer::new(
                gpu.clone(),
                cfg.video.monitor_index,
                cfg.video.capture_cursor,
            )?)
        }
    } else {
        ActiveCapturer::Dxgi(DxgiOutputCapturer::new(
            gpu.clone(),
            cfg.video.monitor_index,
            cfg.video.capture_cursor,
        )?)
    };
    let (sw, sh) = capturer.dimensions();
    let (out_w, out_h) = if sw > 0 && sh > 0 {
        cfg.video.resolution.resolve_dimensions(sw, sh)
    } else {
        (prev_w, prev_h)
    };
    let epoch = capturer.color_epoch();
    let px_fmt = capturer.pixel_format();
    let use_p010 = epoch.is_hdr() || cfg.video.ten_bit_sdr;
    let sp = ColorConvertPipeline::new(gpu.clone(), out_w, out_h, use_p010)?;
    let params = cfg.video.resolve_encode_params(out_w, out_h);
    let enc = NvencEncoder::new(
        &gpu.device,
        &sp.pool_textures(),
        NvencSessionConfig {
            width: out_w,
            height: out_h,
            fps: cfg.video.fps,
            codec: cfg.video.codec,
            input_format: sp.output_format(),
            color_epoch: epoch,
            rate_control: params,
        },
    )?;
    let seq = enc.sequence_params().unwrap_or_default();
    Ok((
        gpu,
        capturer,
        sp,
        enc,
        seq,
        out_w,
        out_h,
        use_p010,
        epoch,
        px_fmt,
        params,
    ))
}

/// Said when a screenshot is asked for while no game (or desktop) is being captured.
const SCREENSHOT_NOT_CAPTURING: &str = "nothing is being captured right now";
/// How long a screenshot waits for a frame, and then for the graphics card to copy it out.
const SCREENSHOT_STEP_TIMEOUT: Duration = Duration::from_secs(2);
/// Each screenshot being saved holds a full frame in memory (66 MB for 4K HDR).
const MAX_SCREENSHOTS_BEING_SAVED: usize = 2;
/// How long [`RecorderHandle::take_screenshot_blocking`] waits: the two steps above plus
/// writing the files, with room for a slow disk.
const SCREENSHOT_REPLY_TIMEOUT: Duration = Duration::from_secs(30);

type ScreenshotReply = Option<Sender<Result<(String, PathBuf)>>>;

struct ScreenshotRequest {
    asked_at: Instant,
    reply: ScreenshotReply,
}

struct ScreenshotInFlight {
    grab: PendingFrameGrab,
    meta: ScreenshotMeta,
    reply: ScreenshotReply,
}

/// Reports a screenshot that was not taken: to whoever waits for it, or, for a hotkey, as
/// a UI event, so the key never does nothing without saying why.
fn fail_screenshot(reply: ScreenshotReply, ui_notifier: &UiNotifier, why: &str) {
    tracing::info!("No screenshot taken: {why}");
    match reply {
        Some(tx) => {
            let _ = tx.send(Err(anyhow!("No screenshot taken: {why}")));
        }
        None => ui_notifier.notify(DaemonUiEvent::PipelineError {
            message: format!("No screenshot taken: {why}."),
        }),
    }
}

/// Saves a screenshot whose frame the graphics card has finished copying: reads the
/// pixels, writes the files, adds the library entry, then makes the thumbnail.
fn spawn_screenshot_worker(
    shot: ScreenshotInFlight,
    cfg: AppConfig,
    paths: LumaClipPaths,
    ui_notifier: UiNotifier,
    being_saved: Arc<AtomicUsize>,
) -> Option<JoinHandle<()>> {
    being_saved.fetch_add(1, Ordering::Relaxed);
    let counter = being_saved.clone();
    // Whoever waits for a reply gets the outcome there; a hotkey or tray request gets it
    // as a UI event (like Save Replay, so a button in the app is not answered twice).
    let from_hotkey = shot.reply.is_none();
    let spawn_failure_notifier = ui_notifier.clone();
    let spawned = thread::Builder::new()
        .name("lumaclip-screenshot".into())
        .spawn(move || {
            let ScreenshotInFlight { grab, meta, reply } = shot;
            let saved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let frame = grab.finish()?;
                save_screenshot(frame, &meta, &cfg, &paths)
            }))
            .unwrap_or_else(|payload| Err(anyhow!("{}", panic_text(payload.as_ref()))));
            counter.fetch_sub(1, Ordering::Relaxed);

            let record = match saved {
                Ok(record) => record,
                Err(e) => {
                    tracing::error!("Screenshot failed: {e:#}");
                    match reply {
                        Some(tx) => {
                            let _ = tx.send(Err(e.context("Screenshot failed")));
                        }
                        None => ui_notifier.notify(DaemonUiEvent::PipelineError {
                            message: format!("Screenshot failed: {e:#}"),
                        }),
                    }
                    return;
                }
            };
            tracing::info!(
                "Screenshot saved: {} ({}x{}, {})",
                record.file_path.display(),
                record.width,
                record.height,
                if record.is_hdr { "HDR" } else { "SDR" }
            );
            match reply {
                Some(tx) => {
                    let _ = tx.send(Ok((record.id.clone(), record.file_path.clone())));
                }
                None => ui_notifier.notify(DaemonUiEvent::ScreenshotSaved {
                    screenshot_id: record.id.clone(),
                    file_path: record.file_path.to_string_lossy().into_owned(),
                    game_name: record.game_name.clone(),
                    is_hdr: record.is_hdr,
                }),
            }

            // The thumbnail comes last: the screenshot is saved without it.
            let thumb = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                make_screenshot_thumbnail(&record, &cfg, &paths)
            }));
            match thumb {
                Ok(Ok(thumb_path)) => {
                    ui_notifier.notify(DaemonUiEvent::ScreenshotThumbnailReady {
                        screenshot_id: record.id,
                        thumbnail_path: thumb_path.to_string_lossy().into_owned(),
                    })
                }
                Ok(Err(e)) => tracing::warn!("No thumbnail for screenshot {}: {e:#}", record.id),
                Err(_) => tracing::error!("Making the thumbnail of screenshot {} crashed", record.id),
            }
        });
    match spawned {
        Ok(handle) => Some(handle),
        Err(e) => {
            // The closure (and the reply in it) is gone: whoever waits sees the channel close.
            being_saved.fetch_sub(1, Ordering::Relaxed);
            tracing::error!("Could not start the screenshot thread: {e}");
            if from_hotkey {
                spawn_failure_notifier.notify(DaemonUiEvent::PipelineError {
                    message: "Screenshot failed: could not start saving it.".into(),
                });
            }
            None
        }
    }
}

fn reap_finished_workers(workers: &mut Vec<JoinHandle<()>>) {
    let mut i = 0;
    while i < workers.len() {
        if workers[i].is_finished() {
            let h = workers.swap_remove(i);
            let _ = h.join();
        } else {
            i += 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_replay_save_job(
    snapshotter: RingSnapshotter,
    wait_for_gop: Option<(u64, Duration)>,
    duration_secs: u32,
    game_name: String,
    game_exe: String,
    cfg: AppConfig,
    paths: LumaClipPaths,
    notify_event: bool,
    ui_notifier: UiNotifier,
    reply: Option<Sender<Result<(String, PathBuf)>>>,
    ticket: SaveTicket,
) -> Option<JoinHandle<()>> {
    let reply_on_spawn_err = reply.clone();
    let ui_on_spawn_err = ui_notifier.clone();
    match thread::Builder::new()
        .name("lumaclip-save-muxer".into())
        .spawn(move || {
            // Counted from when the save was accepted, so that flushing the GOP in progress
            // and getting this thread going are part of it.
            let requested = ticket.accepted;
            let mut waited = Duration::ZERO;
            // A crash in here has to end like any failed save: said out loud, with the
            // "saving" sign taken down (the ticket does that when it goes).
            let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // The partial GOP flushed by the SaveReplay handler travels through the ring
                // I/O thread; give it a moment to be committed so the snapshot includes it.
                if let Some((gop_id, timeout)) = wait_for_gop {
                    if !snapshotter.wait_for_gop(gop_id, timeout) {
                        tracing::warn!(
                            "Save Replay: GOP {gop_id} was not committed to the ring within {} ms; saving what is already buffered",
                            timeout.as_millis()
                        );
                    }
                }
                waited = requested.elapsed();
                execute_replay_save_job(
                    &snapshotter,
                    duration_secs,
                    &game_name,
                    &game_exe,
                    &cfg,
                    &paths,
                    &ui_notifier,
                )
            }));
            let res = attempt.unwrap_or_else(|payload| {
                Err(anyhow!(
                    "the save stopped unexpectedly ({})",
                    panic_text(payload.as_ref())
                ))
            });
            match &res {
                Ok((id, path, dur_ms)) => {
                    // The times before the arrow: the diagnostics export cuts such a line
                    // off at the path (a clip's file name is a window title).
                    tracing::info!(
                        "Saved replay {id} in {} ms ({} ms of it until the newest frames were in the buffer) -> {}",
                        requested.elapsed().as_millis(),
                        waited.as_millis(),
                        path.display()
                    );
                    // The "saving" sign comes down first, naming the clip that takes its
                    // place; then the clip is announced.
                    ticket.saved(id);
                    if notify_event {
                        ui_notifier.notify(DaemonUiEvent::ReplaySaved {
                            clip_id: id.clone(),
                            file_path: path.to_string_lossy().into_owned(),
                            game_name: game_name.clone(),
                            duration_ms: *dur_ms,
                        });
                    }
                }
                Err(e) => {
                    drop(ticket);
                    tracing::error!("Failed to save replay: {e:#}");
                    if notify_event {
                        ui_notifier.notify(DaemonUiEvent::PipelineError {
                            message: format!("Save replay failed: {e:#}"),
                        });
                    }
                }
            }
            let saved_id = res.as_ref().ok().map(|(id, _, _)| id.clone());
            if let Some(tx) = reply {
                let _ = tx.send(res.map(|(id, path, _)| (id, path)));
            }
            // Last, with everyone told: this looks at every clip's file, and nobody should
            // have to wait for that to learn that their clip is saved.
            if let Some(id) = saved_id {
                make_room_after_save(&cfg, &paths, &id, Some(&ui_notifier));
            }
        }) {
        Ok(h) => Some(h),
        Err(e) => {
            // The ticket went with the thread that never ran, so the "saving" sign is down
            // already. What is still owed is the reason.
            tracing::error!("Could not start the save thread: {e}");
            if let Some(tx) = reply_on_spawn_err {
                let _ = tx.send(Err(anyhow!("Failed to spawn save muxer worker: {e}")));
            } else if notify_event {
                ui_on_spawn_err.notify(DaemonUiEvent::PipelineError {
                    message: format!("Save replay failed: the save could not be started ({e})"),
                });
            }
            None
        }
    }
}

fn spawn_manual_save_job(
    spill_path: PathBuf,
    gop_count: usize,
    game_name: String,
    game_exe: String,
    cfg: AppConfig,
    paths: LumaClipPaths,
    ui_notifier: UiNotifier,
) -> Option<JoinHandle<()>> {
    // Said here, on the thread that stopped the recording: its save is on the way.
    let ticket = ui_notifier.begin_save(SaveKind::Recording, &game_name);
    let ui_on_spawn_err = ui_notifier.clone();
    let spill_on_spawn_err = spill_path.clone();
    let spawned = thread::Builder::new()
        .name("lumaclip-save-muxer".into())
        .spawn(move || {
            let _claim = SpillSaveClaim::try_claim(&spill_path);
            // A crash in here ends like a failed save: said out loud, the footage kept.
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                execute_spill_save_job(
                    &spill_path,
                    gop_count,
                    &game_name,
                    &game_exe,
                    &cfg,
                    &paths,
                    &ui_notifier,
                )
            }))
            .unwrap_or_else(|payload| {
                Err(anyhow!(
                    "the save stopped unexpectedly ({})",
                    panic_text(payload.as_ref())
                ))
            });
            match res {
                Ok((id, path, dur_ms)) => {
                    // Only now is the footage safely in an MP4: the spill can go.
                    remove_spill_and_progress(&spill_path);
                    tracing::info!("Saved manual recording {id} -> {}", path.display());
                    ticket.saved(&id);
                    ui_notifier.notify(DaemonUiEvent::ReplaySaved {
                        clip_id: id,
                        file_path: path.to_string_lossy().into_owned(),
                        game_name,
                        duration_ms: dur_ms,
                    });
                }
                Err(e) => {
                    drop(ticket);
                    // The spill file is the ONLY copy of the recording. Keep it so
                    // `recover_orphaned_manual_spills` can retry the next time capture starts.
                    tracing::error!(
                        "Failed to save manual recording: {e:#} (footage kept at {})",
                        spill_path.display()
                    );
                    ui_notifier.notify(DaemonUiEvent::PipelineError {
                        message: format!(
                            "Failed to save manual recording: {e:#}. Your footage was kept and LumaClip will try to save it again the next time recording starts."
                        ),
                    });
                }
            }
        });
    match spawned {
        Ok(h) => Some(h),
        Err(e) => {
            // The ticket went with the thread that never ran. The recording is still in
            // its spill file, which the next start of the recorder picks up; this used to
            // end without a word.
            tracing::error!(
                "Could not start saving the manual recording: {e} (footage kept at {})",
                spill_on_spawn_err.display()
            );
            ui_on_spawn_err.notify(DaemonUiEvent::PipelineError {
                message: format!(
                    "Failed to save manual recording: the save could not be started ({e}). Your footage was kept and LumaClip will try to save it again the next time recording starts."
                ),
            });
            None
        }
    }
}

/// Consecutive encoder failures before retries are spaced out / the user is told.
const ENCODER_FAILURES_BEFORE_BACKOFF: u32 = 3;
const ENCODER_FAILURES_BEFORE_NOTICE: u32 = 6;

/// Delay before the next NVENC rebuild after `failures` consecutive failures
/// (none for the first few, then 250 ms doubling up to 5 s).
fn encoder_retry_delay(failures: u32) -> Duration {
    if failures < ENCODER_FAILURES_BEFORE_BACKOFF {
        return Duration::ZERO;
    }
    let exp = (failures - ENCODER_FAILURES_BEFORE_BACKOFF).min(5);
    Duration::from_millis((250u64 << exp).min(5_000))
}

fn note_encoder_failure(
    failures: &mut u32,
    retry_at: &mut Instant,
    ui_notifier: &UiNotifier,
    error: &str,
) {
    *failures = failures.saturating_add(1);
    *retry_at = Instant::now() + encoder_retry_delay(*failures);
    if *failures == ENCODER_FAILURES_BEFORE_NOTICE {
        ui_notifier.notify(DaemonUiEvent::PipelineError {
            message: format!(
                "The video encoder keeps failing, so nothing is being recorded right now ({error}). LumaClip will keep retrying; updating the NVIDIA driver or lowering the recording quality may help."
            ),
        });
    }
}

/// Spill files a save worker in this process is muxing right now. A save worker can outlive
/// the pipeline thread that started it; without this, recovery on the next pipeline start
/// would mux the same spill a second time and produce a duplicate clip.
static SPILLS_BEING_SAVED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

struct SpillSaveClaim(PathBuf);

impl SpillSaveClaim {
    /// Returns `None` when another worker already owns this spill.
    fn try_claim(path: &Path) -> Option<Self> {
        let mut claimed = SPILLS_BEING_SAVED.lock();
        if claimed.iter().any(|p| p == path) {
            return None;
        }
        claimed.push(path.to_path_buf());
        Some(Self(path.to_path_buf()))
    }
}

impl Drop for SpillSaveClaim {
    fn drop(&mut self) {
        SPILLS_BEING_SAVED.lock().retain(|p| p != &self.0);
    }
}

/// Spill files younger than this may still be written by a live recording and are left alone.
const ORPHAN_SPILL_MIN_AGE: Duration = Duration::from_secs(30);

fn find_orphaned_manual_spills(cache_dir: &Path, min_age: Duration) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("manual_") && name.ends_with(".luma")
        })
        .filter(|e| {
            e.metadata()
                .ok()
                .filter(|m| m.is_file())
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age >= min_age)
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// Saves manual recordings whose spill file was left behind by a crash, a power cut or a failed
/// save (for example the clips drive was full or unplugged). Runs on a background worker.
fn recover_orphaned_manual_spills(
    cfg: AppConfig,
    paths: LumaClipPaths,
    ui_notifier: UiNotifier,
    min_age: Duration,
) -> Option<JoinHandle<()>> {
    let mut orphans = find_orphaned_manual_spills(&paths.cache_dir, min_age);
    if let Some(ring_dir) = cfg.buffer.ring_dir.as_ref().filter(|d| **d != paths.cache_dir) {
        orphans.extend(find_orphaned_manual_spills(ring_dir, min_age));
    }
    if orphans.is_empty() {
        return None;
    }
    spawn_spill_recovery(orphans, cfg, paths, ui_notifier)
}

fn spawn_spill_recovery(
    spills: Vec<PathBuf>,
    cfg: AppConfig,
    paths: LumaClipPaths,
    ui_notifier: UiNotifier,
) -> Option<JoinHandle<()>> {
    thread::Builder::new()
        .name("lumaclip-spill-recovery".into())
        .spawn(move || {
            recover_spills_at_startup(&spills, &cfg, &paths, &ui_notifier, |spill| {
                recover_one_spill(spill, &cfg, &paths, &ui_notifier, true)
            });
        })
        .ok()
}

/// What became of one left-over recording.
#[derive(Debug)]
enum SpillRecovery {
    /// It is a clip in the library now and the spill file is gone.
    Saved,
    /// Nothing in it was left to save; the file was removed.
    Discarded,
    /// Saving it failed. `crashed`: the code saving it panicked, rather than returning an
    /// error.
    Failed { error: anyhow::Error, crashed: bool },
}

/// The caller holds the [`SpillSaveClaim`] for `spill_path`. `discard_unreadable`: remove
/// a file with nothing (more) in it to save (right for a fresh left-over, which never held
/// more; wrong for a recording that was set aside, which did when it was put there).
/// A file that could not be read is never removed: that says nothing about what is in it.
fn recover_one_spill(
    spill_path: &Path,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui_notifier: &UiNotifier,
    discard_unreadable: bool,
) -> SpillRecovery {
    recover_scanned_spill(
        spill_path,
        scan_spill_gops(spill_path),
        ui_notifier,
        discard_unreadable,
        |gop_count| {
            execute_spill_save_job(
                spill_path,
                gop_count,
                "Recovered Recording",
                "unknown.exe",
                cfg,
                paths,
                ui_notifier,
            )
        },
    )
}

/// `scan`: what [`scan_spill_gops`] found in the file. `save(n)`: saves what is not saved
/// yet of its first `n` records ([`execute_spill_save_job`] outside tests).
fn recover_scanned_spill(
    spill_path: &Path,
    scan: Result<SpillScan>,
    ui_notifier: &UiNotifier,
    discard_unreadable: bool,
    mut save: impl FnMut(usize) -> Result<(String, PathBuf, u64)>,
) -> SpillRecovery {
    let saved_notice = |(id, path, dur_ms): (String, PathBuf, u64)| {
        ui_notifier.notify(DaemonUiEvent::ReplaySaved {
            clip_id: id,
            file_path: path.to_string_lossy().into_owned(),
            game_name: "Recovered Recording".into(),
            duration_ms: dur_ms,
        });
    };
    let scan = match scan {
        Ok(scan) => scan,
        Err(e) => {
            // Could not be opened (locked, drive trouble): kept, and reported, so a file
            // that stays unreadable does not sit there unnoticed for ever.
            return SpillRecovery::Failed {
                error: e.context(SpillReadFailure).context(SpillSaveStage::Read),
                crashed: false,
            };
        }
    };
    let readable = scan.readable;
    if let Some(read_error) = scan.read_failure {
        // A stretch of the file could not be read. Footage may follow it, so the file is
        // kept whatever else happens. What comes before it is saved now rather than
        // never: a stretch that stays unreadable (a failing disk) would otherwise hold
        // back the whole recording. The progress note makes a later attempt, should the
        // rest become readable, continue after this part instead of saving it twice.
        let mut error = read_error.context(SpillSaveStage::Read);
        if readable > read_spill_progress(spill_path) {
            match save(readable) {
                Ok(saved) => {
                    write_spill_progress(spill_path, readable);
                    tracing::warn!(
                        "Saved the {readable} GOPs before an unreadable stretch of {} -> {}",
                        spill_path.display(),
                        saved.1.display()
                    );
                    saved_notice(saved);
                    error = error.context("the part before the unreadable stretch was saved as a clip");
                }
                Err(save_error) => tracing::warn!(
                    "Could not save the readable part of {}: {save_error:#}",
                    spill_path.display()
                ),
            }
        }
        return SpillRecovery::Failed {
            error,
            crashed: false,
        };
    }
    if readable == 0 {
        if !discard_unreadable {
            return SpillRecovery::Failed {
                error: anyhow!("no readable footage was found in it")
                    .context(SpillSaveStage::Read),
                crashed: false,
            };
        }
        tracing::warn!(
            "Discarding manual recording spill with no intact footage: {}",
            spill_path.display()
        );
        remove_spill_and_progress(spill_path);
        return SpillRecovery::Discarded;
    }
    let saved_before = read_spill_progress(spill_path);
    if saved_before > readable && !discard_unreadable {
        // Fewer parts can be read from it now than were saved from it once: something
        // happened to the file or to how it is read. Same answer as above: kept.
        return SpillRecovery::Failed {
            error: anyhow!("fewer parts of it can be read now than were saved before")
                .context(SpillSaveStage::Read),
            crashed: false,
        };
    }
    if saved_before >= readable {
        // Every part that is in it was saved; only the clean-up was interrupted (the save
        // job notes its progress after the last part too).
        remove_spill_and_progress(spill_path);
        return SpillRecovery::Discarded;
    }
    match save(readable) {
        Ok(saved) => {
            remove_spill_and_progress(spill_path);
            tracing::info!(
                "Recovered manual recording {} ({readable} GOPs) -> {}",
                saved.0,
                saved.1.display()
            );
            saved_notice(saved);
            SpillRecovery::Saved
        }
        Err(error) => SpillRecovery::Failed {
            // A crash while adding the clip to the library arrives as an error; it is
            // still a crash (see `contain_recovery_panic`).
            crashed: error.downcast_ref::<ClipSaveCrashed>().is_some(),
            error,
        },
    }
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no details".into())
}

/// Runs the recovery of one recording so that a panic in it (the muxer on damaged data,
/// say) comes back as a failure of that recording. Unguarded, it ended the worker: the
/// recordings after it were never looked at, on this start or any later one, because the
/// same file crashed the worker again each time.
fn contain_recovery_panic(recover: impl FnOnce() -> SpillRecovery) -> SpillRecovery {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(recover)) {
        Ok(outcome) => outcome,
        Err(payload) => {
            let what = panic_text(payload.as_ref());
            SpillRecovery::Failed {
                error: anyhow!("saving it stopped unexpectedly ({what})"),
                crashed: true,
            }
        }
    }
}

/// The recovery pass at recorder start: every recording gets its turn, and one that fails
/// is counted towards being set aside. `recover` is [`recover_one_spill`] outside tests.
fn recover_spills_at_startup(
    spills: &[PathBuf],
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui_notifier: &UiNotifier,
    mut recover: impl FnMut(&Path) -> SpillRecovery,
) {
    for spill_path in spills {
        // Held until the failure is counted and the file possibly moved away.
        let Some(_claim) = SpillSaveClaim::try_claim(spill_path) else {
            continue; // a save worker from an earlier pipeline run is still on it
        };
        let SpillRecovery::Failed { error: e, crashed } =
            contain_recovery_panic(|| recover(spill_path))
        else {
            continue;
        };
        // A crash is never the disk's doing: it counts against the recording, so a file
        // that crashes the saver each time is set aside instead of retried for ever.
        // Nor is a file that cannot be read left to be reported at every start for ever:
        // after as many occasions it is set aside (kept, with Try Again) like the others.
        let unreadable = e.downcast_ref::<SpillReadFailure>().is_some();
        let environmental =
            !crashed && !unreadable && save_failure_is_environmental(&e, spill_path, cfg);
        match note_failed_recovery(spill_path, environmental) {
            FailedRecovery::WillRetry => {
                tracing::warn!(
                    "Could not recover manual recording {} yet (will retry next start): {e:#}",
                    spill_path.display()
                );
                ui_notifier.notify(DaemonUiEvent::PipelineError {
                    message: format!(
                        "An earlier recording is still waiting to be saved and could not be recovered yet: {e:#}. LumaClip will try again the next time recording starts."
                    ),
                });
            }
            FailedRecovery::SetAside(kept) => {
                if let Some(folder) = kept.parent() {
                    remember_unsaved_folder(&paths.cache_dir, folder);
                }
                if unreadable {
                    // Nothing is wrong with the recording as far as anyone knows. Forget
                    // that this version is done with the set-aside recordings, so the
                    // next starts try it again by themselves (a few times at most).
                    let _ = std::fs::remove_file(paths.cache_dir.join(UNSAVED_TRIED_BY_FILE));
                }
                tracing::error!(
                    "Giving up on manual recording {} after {MAX_SPILL_RECOVERY_ATTEMPTS} failed recoveries; kept at {}: {e:#}",
                    spill_path.display(),
                    kept.display()
                );
                ui_notifier.notify(DaemonUiEvent::PipelineError {
                    // The path comes first: the tray balloon cuts long
                    // messages, and this is the only place it is shown.
                    message: if read_spill_progress(&kept) > 0 {
                        format!(
                            "Only part of an earlier recording could be saved and LumaClip has stopped retrying. The part is in your clips; the recording itself was kept, not deleted: {} (see README.txt there). Reason: {e:#}",
                            kept.display()
                        )
                    } else {
                        format!(
                            "An earlier recording could not be saved and LumaClip has stopped retrying. It was kept, not deleted: {} (see README.txt there). Reason: {e:#}",
                            kept.display()
                        )
                    },
                });
            }
        }
    }
}

/// Result of [`retry_unsaved_recordings`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnsavedRetryOutcome {
    /// Recordings that are clips in the library now.
    pub saved: usize,
    /// Recordings that still could not be saved; they stay where they were.
    pub failed: usize,
    /// Files whose every part had been saved before; only the left-over file was removed.
    pub discarded: usize,
    /// Why the last failed one failed.
    pub last_error: Option<String>,
    /// How many of `failed` say nothing about the recording: it was busy, could not be
    /// read, or the clips drive was missing or too full. Another attempt may go differently.
    pub postponed: usize,
}

/// One more attempt at the recordings that were set aside, on request (Settings > Storage).
/// Each is saved from where it lies: one that fails again simply stays there, uncounted.
/// Blocks until all are done, which can take minutes for long recordings.
pub fn retry_unsaved_recordings(
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui_notifier: &UiNotifier,
) -> UnsavedRetryOutcome {
    // `false`: a set-aside recording is never deleted for being unreadable. It held
    // footage when it was set aside, so "nothing readable" now means a read error, damage
    // or a reader that changed, and the user was told the data is kept.
    retry_unsaved_recordings_with(cfg, paths, |spill| {
        if !clips_drive_has_room_for(spill, cfg) {
            // Known before writing gigabytes only to run out of room.
            return SpillRecovery::Failed {
                error: anyhow!(
                    "the clips drive is missing or has less free space than the recording needs"
                ),
                crashed: false,
            };
        }
        recover_one_spill(spill, cfg, paths, ui_notifier, false)
    })
}

/// `recover` is [`recover_one_spill`] outside tests.
fn retry_unsaved_recordings_with(
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    mut recover: impl FnMut(&Path) -> SpillRecovery,
) -> UnsavedRetryOutcome {
    let mut outcome = UnsavedRetryOutcome::default();
    for folder in list_unsaved_recordings(cfg, paths).folders {
        for spill_path in set_aside_spills_in(&folder) {
            let Some(_claim) = SpillSaveClaim::try_claim(&spill_path) else {
                outcome.failed += 1;
                outcome.postponed += 1;
                outcome.last_error = Some("it is being saved right now".into());
                continue;
            };
            match contain_recovery_panic(|| recover(&spill_path)) {
                SpillRecovery::Saved => outcome.saved += 1,
                SpillRecovery::Discarded => outcome.discarded += 1,
                SpillRecovery::Failed { error, crashed } => {
                    tracing::warn!(
                        "Set-aside recording {} still cannot be saved: {error:#}",
                        spill_path.display()
                    );
                    outcome.failed += 1;
                    if !crashed && save_failure_is_environmental(&error, &spill_path, cfg) {
                        outcome.postponed += 1;
                    }
                    outcome.last_error = Some(format!("{error:#}"));
                }
            }
        }
        // Nothing left in it: take the note and the folder away again.
        if set_aside_spills_in(&folder).is_empty() {
            let _ = std::fs::remove_file(folder.join("README.txt"));
            let _ = std::fs::remove_dir(&folder); // only succeeds when it is empty
        }
    }
    outcome
}

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// In the cache folder: the LumaClip version that last gave the set-aside recordings a
/// fair try of its own.
const UNSAVED_TRIED_BY_FILE: &str = "unsaved-recordings-tried-by.txt";

/// A version whose tries keep failing for reasons outside the recordings stops after this
/// many (a stretch that never becomes readable would otherwise be read again at every start).
const MAX_POSTPONED_UNSAVED_RETRIES: u32 = 3;

fn write_unsaved_retry_note(cache_dir: &Path, text: &str) {
    if let Err(e) = std::fs::write(cache_dir.join(UNSAVED_TRIED_BY_FILE), text) {
        tracing::warn!("Could not note which version tried the set-aside recordings: {e}");
    }
}

/// `version` is done with the set-aside recordings.
fn note_unsaved_tried_by(cache_dir: &Path, version: &str) {
    write_unsaved_retry_note(cache_dir, version);
}

/// `version` has tried `tries` times and something outside the recordings was in the way.
fn note_unsaved_postponed(cache_dir: &Path, version: &str, tries: u32) {
    write_unsaved_retry_note(cache_dir, &format!("{version} postponed {tries}"));
}

fn read_unsaved_retry_note(cache_dir: &Path) -> Vec<String> {
    std::fs::read_to_string(cache_dir.join(UNSAVED_TRIED_BY_FILE))
        .map(|text| text.split_whitespace().map(str::to_string).collect())
        .unwrap_or_default()
}

/// The version that is done with the set-aside recordings, if the note names one.
fn unsaved_tried_by(cache_dir: &Path) -> Option<String> {
    match read_unsaved_retry_note(cache_dir).as_slice() {
        [version] => Some(version.clone()),
        _ => None,
    }
}

/// How often `version` has tried without a fair result, and how long ago the last time
/// was (`None`: unknown, the clock was set back since).
fn unsaved_postponed_tries(cache_dir: &Path, version: &str) -> Option<(u32, Option<Duration>)> {
    let note = read_unsaved_retry_note(cache_dir);
    let [noted, word, tries] = note.as_slice() else {
        return None;
    };
    if noted != version || word != "postponed" {
        return None;
    }
    let age = std::fs::metadata(cache_dir.join(UNSAVED_TRIED_BY_FILE))
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.elapsed().ok());
    Some((tries.parse().ok()?, age))
}

/// A newer LumaClip may be able to save what an older one could not (a fixed muxer, say).
/// So when recording starts and there are set-aside recordings that this version has not
/// tried yet, it tries them once, in the background. What still fails stays set aside and
/// is left alone until the next version or a click on Try Again.
///
/// "Tried" means a fair try: while any of them fails for a reason outside the recording
/// (clips drive not there yet or full, file busy or unreadable) the version is not done
/// and a later start tries again: at most [`MAX_POSTPONED_UNSAVED_RETRIES`] times, and not
/// within [`SPILL_FAILURE_SPACING`] of the last one. A recording this version set aside
/// itself gets one such extra try as well; that costs one attempt and keeps the note to a
/// single writer.
fn retry_unsaved_after_update(
    cfg: AppConfig,
    paths: LumaClipPaths,
    ui_notifier: UiNotifier,
    version: &'static str,
) -> Option<JoinHandle<()>> {
    if unsaved_tried_by(&paths.cache_dir).as_deref() == Some(version) {
        return None;
    }
    let postponed = unsaved_postponed_tries(&paths.cache_dir, version);
    match postponed {
        // Tried a moment ago; whatever was in the way most likely still is.
        Some((_, Some(age))) if age < SPILL_FAILURE_SPACING => return None,
        // The note is dated in the future (the clock was set back since), so it cannot
        // say how long ago that was. Date it again and wait from now.
        Some((tries, None)) => {
            note_unsaved_postponed(&paths.cache_dir, version, tries);
            return None;
        }
        _ => {}
    }
    if list_unsaved_recordings(&cfg, &paths).count == 0 {
        return None; // nothing to try; the note is written when something is set aside
    }
    thread::Builder::new()
        .name("lumaclip-unsaved-retry".into())
        .spawn(move || {
            let outcome = retry_unsaved_recordings(&cfg, &paths, &ui_notifier);
            tracing::info!(
                "LumaClip {version} tried the set-aside recordings: {} saved, {} still cannot be saved, {} of those for a reason outside the recording{}",
                outcome.saved,
                outcome.failed,
                outcome.postponed,
                outcome
                    .last_error
                    .as_deref()
                    .map(|e| format!(" ({e})"))
                    .unwrap_or_default()
            );
            let tries = postponed.map_or(0, |(tries, _)| tries) + 1;
            if outcome.postponed == 0 || tries >= MAX_POSTPONED_UNSAVED_RETRIES {
                note_unsaved_tried_by(&paths.cache_dir, version);
            } else {
                note_unsaved_postponed(&paths.cache_dir, version, tries);
            }
        })
        .ok()
}

/// The recordings in one set-aside folder, by the same rule [`list_unsaved_recordings`]
/// counts them (no age filter: a file dated in the future is one too).
fn set_aside_spills_in(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("manual_")
                && name.ends_with(".luma")
                && e.metadata().is_ok_and(|m| m.is_file())
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

pub(crate) fn sanitize_clip_stem(game_name: &str) -> String {
    let mut collapsed = String::new();
    let mut prev_sep = false;
    for ch in game_name.trim().chars() {
        let mapped = if ch.is_alphanumeric() || ch == '-' {
            prev_sep = false;
            ch
        } else {
            if prev_sep {
                continue;
            }
            prev_sep = true;
            '_'
        };
        collapsed.push(mapped);
    }
    let trimmed = collapsed.trim_matches(|c| c == '_' || c == '-');
    let capped = if trimmed.chars().count() > 40 {
        trimmed
            .chars()
            .take(40)
            .collect::<String>()
            .trim_end_matches(|c| c == '_' || c == '-')
            .to_string()
    } else {
        trimmed.to_string()
    };
    if capped.is_empty() {
        "Desktop".to_string()
    } else {
        capped
    }
}

/// Makes the folder that `what` ("clips", "screenshots") are about to be written to. When
/// that fails because the drive is not connected (a memory card that was taken out, an
/// external drive that is switched off), the error says so and what to do, instead of the
/// bare Windows error ("The system cannot find the path specified").
pub(crate) fn ensure_output_folder(dir: &Path, what: &str) -> Result<()> {
    let Err(e) = std::fs::create_dir_all(dir) else {
        return Ok(());
    };
    Err(match ClipCatalog::offline_drive(dir) {
        Some(drive) => anyhow!(
            "{drive} is not connected, and that is where your {what} are saved. Reconnect it, or choose another clips folder in Settings"
        ),
        None => anyhow!(e).context(format!(
            "could not create the {what} folder '{}'",
            dir.display()
        )),
    })
}

fn build_unique_clip_dest(
    clip_id: &str,
    game_name: &str,
    cfg: &AppConfig,
) -> Result<(chrono::DateTime<Utc>, PathBuf)> {
    let now = Utc::now();
    let layout = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir);
    ensure_output_folder(&layout.clips_dir, "clips")?;

    let stem = sanitize_clip_stem(game_name);
    let short_id = &clip_id[..8.min(clip_id.len())];
    let filename = format!(
        "{stem}_{}_{short_id}.mp4",
        now.with_timezone(&chrono::Local)
            .format("%Y-%m-%d_%H-%M-%S_%3f")
    );
    Ok((now, layout.clips_dir.join(filename)))
}

fn execute_replay_save_job(
    snapshotter: &RingSnapshotter,
    duration_secs: u32,
    game_name: &str,
    game_exe: &str,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui_notifier: &UiNotifier,
) -> Result<(String, PathBuf, u64)> {
    let clip_id = Uuid::new_v4().to_string();
    let (now, mp4_path) = build_unique_clip_dest(&clip_id, game_name, cfg)?;

    // Dispatch on the ring's real backend, not the configured one: after a failed disk-ring
    // open the recorder buffers in RAM while the config still says DiskCircular.
    let mux = match snapshotter.mode() {
        RingStorageMode::DiskCircular => {
            let slots = snapshotter.snapshot_slots(duration_secs)?;
            if slots.is_empty() {
                return Err(anyhow!(
                    "Replay buffer is still filling — try again in 2 seconds"
                ));
            }
            let mux_slots = |slots: Vec<_>| {
                mux_newest_run(
                    slots.len(),
                    |start| {
                        let part = slots[start..].to_vec();
                        mux_gop_reader_to_mp4(
                            part.len(),
                            || {
                                // One open file and one buffer per pass over the replay.
                                let mut reader = snapshotter.slot_reader()?;
                                Ok(part
                                    .clone()
                                    .into_iter()
                                    .map(move |slot| reader.read(&slot)))
                            },
                            cfg.audio.aac_bitrate_kbps,
                            &mp4_path,
                        )
                    },
                    |mux| mux.gops_muxed,
                )
            };
            match mux_slots(slots) {
                Ok(mux) => mux,
                Err(first_err) => {
                    // The recorder keeps writing while a save reads: on a nearly full ring
                    // the oldest slot of the snapshot can be overwritten before it is read.
                    // A fresh snapshot no longer contains that slot, so try once more.
                    tracing::warn!("Replay save failed ({first_err:#}); retrying with a fresh snapshot");
                    let slots = snapshotter.snapshot_slots(duration_secs)?;
                    if slots.is_empty() {
                        return Err(first_err);
                    }
                    mux_slots(slots)?
                }
            }
        }
        RingStorageMode::RamOnly => {
            let gops = snapshotter.snapshot_last(duration_secs)?;
            if gops.is_empty() {
                return Err(anyhow!(
                    "Replay buffer is still filling — try again in 2 seconds"
                ));
            }
            mux_newest_run(
                gops.len(),
                |start| {
                    mux_gop_reader_to_mp4(
                        gops.len() - start,
                        || Ok(gops[start..].iter().cloned().map(Ok)),
                        cfg.audio.aac_bitrate_kbps,
                        &mp4_path,
                    )
                },
                |mux| mux.gops_muxed,
            )?
        }
    };

    finalize_saved_clip(
        clip_id,
        now,
        mp4_path,
        mux,
        game_name,
        game_exe,
        cfg,
        paths,
        ui_notifier,
    )
}

/// A replay is about the newest footage. The muxer ends a file where the recording changes
/// size, codec or HDR state, so when the buffer spans such a change the file is written
/// again from that point, until it holds the newest run. `mux(start)` muxes the GOPs from
/// index `start` on and `muxed` says how many of them the file took.
fn mux_newest_run<R>(
    total: usize,
    mut mux: impl FnMut(usize) -> Result<R>,
    muxed: impl Fn(&R) -> usize,
) -> Result<R> {
    let mut start = 0usize;
    loop {
        let res = mux(start)?;
        let taken = muxed(&res);
        if taken == 0 || start + taken >= total {
            return Ok(res);
        }
        start += taken;
    }
}

/// Next to a spill file: how many of its GOPs are already saved as clips. A recording that
/// changes format is saved as several clips; if a later one fails, the retry must not save
/// the earlier ones again (on every start, for a part that can never be muxed).
fn spill_progress_path(spill_path: &Path) -> PathBuf {
    let mut name = spill_path.as_os_str().to_owned();
    name.push(".saved");
    PathBuf::from(name)
}

fn read_spill_progress(spill_path: &Path) -> usize {
    std::fs::read_to_string(spill_progress_path(spill_path))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

fn write_spill_progress(spill_path: &Path, saved_gops: usize) {
    if let Err(e) = std::fs::write(spill_progress_path(spill_path), saved_gops.to_string()) {
        tracing::warn!(
            "Could not note save progress for {}: {e}",
            spill_path.display()
        );
    }
}

/// Removes a spill file whose footage is safely saved (or has none), with its notes.
fn remove_spill_and_progress(spill_path: &Path) {
    match std::fs::remove_file(spill_path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            // Still there (held open by another program): its notes stay with it, so the
            // next start sees what was saved and removes it instead of saving it again.
            tracing::warn!(
                "Could not remove the recording file {} yet: {e}",
                spill_path.display()
            );
            return;
        }
    }
    let _ = std::fs::remove_file(spill_progress_path(spill_path));
    let _ = std::fs::remove_file(spill_failures_path(spill_path));
}

/// A recording whose recovery failed on this many separate occasions is set aside.
const MAX_SPILL_RECOVERY_ATTEMPTS: u32 = 3;
/// Failures closer together than this are one occasion: the recorder can restart several
/// times a minute while the same problem lasts.
const SPILL_FAILURE_SPACING: Duration = Duration::from_secs(10 * 60);
/// Folder (next to the spill files) for recordings LumaClip has given up on.
const UNSAVED_RECORDINGS_DIR: &str = "unsaved-recordings";

/// Next to a spill file: on how many occasions saving it has failed.
fn spill_failures_path(spill_path: &Path) -> PathBuf {
    let mut name = spill_path.as_os_str().to_owned();
    name.push(".failures");
    PathBuf::from(name)
}

fn next_failure_count(previous: u32, since_last: Option<Duration>) -> u32 {
    match since_last {
        Some(age) if previous > 0 && age < SPILL_FAILURE_SPACING => previous,
        _ => previous.saturating_add(1),
    }
}

/// Counts one more failed recovery of this spill and returns the total.
fn record_spill_failure(spill_path: &Path) -> u32 {
    let note = spill_failures_path(spill_path);
    let previous = std::fs::read_to_string(&note)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let since_last = std::fs::metadata(&note)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.elapsed().ok());
    // A note dated in the future (the clock was set back since) cannot say how long ago
    // the last failure was. Count this one as the same occasion and date the note again,
    // instead of letting every quick restart count.
    let clock_went_back = previous > 0 && since_last.is_none();
    let count = if clock_went_back {
        previous
    } else {
        next_failure_count(previous, since_last)
    };
    if count != previous || clock_went_back {
        if let Err(e) = std::fs::write(&note, count.to_string()) {
            tracing::warn!("Could not note a failed recovery of {}: {e}", spill_path.display());
        }
    }
    count
}

/// Which half of saving a spill failed. Attached to the error as context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpillSaveStage {
    /// Looking at what the spill file holds, before anything is written.
    Read,
    /// Turning the recorded data into an MP4 file.
    Mux,
    /// Everything after the MP4 exists: thumbnail, catalogue entry.
    Finalize,
}

impl std::fmt::Display for SpillSaveStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Read => "reading the recording",
            Self::Mux => "writing the clip file",
            Self::Finalize => "adding the clip to the library",
        })
    }
}

/// Whether a failed save says something about the recording itself. Only then is it held
/// against the recording; everything else is the PC's state at that moment and may well
/// work next time.
///
/// The recording is at fault only when the muxer rejected its data: the failure happened
/// while writing the MP4 and no file operation failed (a full disk, a missing drive, a file
/// held by a scanner all surface as I/O errors). An I/O error about the content of the
/// spill (`InvalidData`, `UnexpectedEof`) is the recording's fault too. A failure after the
/// MP4 was written (catalogue locked or on a full drive, thumbnail) never is.
fn failure_is_the_recordings_fault(err: &anyhow::Error) -> bool {
    if !matches!(
        err.downcast_ref::<SpillSaveStage>(),
        Some(SpillSaveStage::Read | SpillSaveStage::Mux)
    ) {
        return false;
    }
    err.chain()
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .all(|io| {
            matches!(
                io.kind(),
                std::io::ErrorKind::InvalidData | std::io::ErrorKind::UnexpectedEof
            )
        })
}

/// The opposite of [`failure_is_the_recordings_fault`], plus the case that does not always
/// surface as an I/O error: the clips drive is missing or has less room than the recording.
fn save_failure_is_environmental(err: &anyhow::Error, spill_path: &Path, cfg: &AppConfig) -> bool {
    !failure_is_the_recordings_fault(err) || !clips_drive_has_room_for(spill_path, cfg)
}

/// Whether the clips drive is there and has at least the recording's size free (a clip is
/// about as large as the recording it is made from).
fn clips_drive_has_room_for(spill_path: &Path, cfg: &AppConfig) -> bool {
    let clips_dir = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir;
    // The clips folder is created on the first save; until then its drive is what counts.
    let mut on_drive = clips_dir.as_path();
    while !on_drive.exists() {
        match on_drive.parent() {
            Some(parent) => on_drive = parent,
            None => break,
        }
    }
    let needed = std::fs::metadata(spill_path).map(|m| m.len()).unwrap_or(0);
    free_space_bytes(on_drive).is_some_and(|free| free >= needed)
}

/// Left in the folder for set-aside recordings, so whoever finds multi-gigabyte files
/// there knows what they are.
const UNSAVED_RECORDINGS_README: &str = "LumaClip could not turn the recordings in this folder into clips and has stopped trying.\r\n\r\nLumaClip tries them once more by itself after an update. To have it try at any other time: open LumaClip's Settings, go to the Buffer & Privacy tab and click Try Again.\r\nTo free the disk space: delete the files.\r\n";

/// Moves a spill (and its progress note) into the folder for recordings that are no longer
/// retried. Nothing is deleted: the footage stays on disk for the user to deal with.
fn set_spill_aside(spill_path: &Path) -> Result<PathBuf> {
    let dir = spill_path
        .parent()
        .ok_or_else(|| anyhow!("spill file has no folder"))?
        .join(UNSAVED_RECORDINGS_DIR);
    std::fs::create_dir_all(&dir)?;
    let name = spill_path
        .file_name()
        .ok_or_else(|| anyhow!("spill file has no name"))?;
    let dest = dir.join(name);
    let saved_gops = read_spill_progress(spill_path);
    std::fs::rename(spill_path, &dest)?;
    // The progress note is written afresh next to the moved file rather than moved: a
    // failed second rename would leave the recording without it and a stray note behind.
    if saved_gops > 0 {
        write_spill_progress(&dest, saved_gops);
    }
    let _ = std::fs::remove_file(spill_progress_path(spill_path));
    let _ = std::fs::remove_file(spill_failures_path(spill_path));
    let readme = dir.join("README.txt");
    if !readme.exists() {
        let _ = std::fs::write(&readme, UNSAVED_RECORDINGS_README);
    }
    Ok(dest)
}

/// Recordings LumaClip gave up saving and set aside, for display in Settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnsavedRecordings {
    pub count: usize,
    pub total_bytes: u64,
    /// The folders that hold at least one of them.
    pub folders: Vec<PathBuf>,
}

/// In the cache folder: every other folder a recording was set aside in. The buffer folder
/// can be changed in Settings afterwards, and the files must stay findable.
const UNSAVED_FOLDERS_INDEX: &str = "unsaved-recordings-folders.txt";

fn same_folder(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

fn remembered_unsaved_folders(cache_dir: &Path) -> Vec<PathBuf> {
    std::fs::read_to_string(cache_dir.join(UNSAVED_FOLDERS_INDEX))
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}

fn remember_unsaved_folder(cache_dir: &Path, folder: &Path) {
    if same_folder(folder, &cache_dir.join(UNSAVED_RECORDINGS_DIR))
        || remembered_unsaved_folders(cache_dir)
            .iter()
            .any(|known| same_folder(known, folder))
    {
        return;
    }
    use std::io::Write;
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(cache_dir.join(UNSAVED_FOLDERS_INDEX))
        .and_then(|mut f| writeln!(f, "{}", folder.display()));
    if let Err(e) = written {
        tracing::warn!("Could not note where a recording was set aside: {e}");
    }
}

/// Finds the set-aside recordings: next to the cache, next to the current buffer folder,
/// and in every folder one was set aside in earlier (a recording is set aside inside the
/// folder its spill file was in).
pub fn list_unsaved_recordings(cfg: &AppConfig, paths: &LumaClipPaths) -> UnsavedRecordings {
    let mut candidates = vec![paths.cache_dir.join(UNSAVED_RECORDINGS_DIR)];
    if let Some(ring_dir) = cfg.buffer.ring_dir.as_ref() {
        candidates.push(ring_dir.join(UNSAVED_RECORDINGS_DIR));
    }
    candidates.extend(remembered_unsaved_folders(&paths.cache_dir));
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in candidates {
        if !dirs.iter().any(|known| same_folder(known, &dir)) {
            dirs.push(dir);
        }
    }

    let mut found = UnsavedRecordings::default();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut any = false;
        for entry in entries.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_file() && name.starts_with("manual_") && name.ends_with(".luma") {
                found.count += 1;
                found.total_bytes += meta.len();
                any = true;
            }
        }
        if any {
            found.folders.push(dir);
        }
    }
    found
}

/// What became of a recording whose recovery just failed.
#[derive(Debug, PartialEq)]
enum FailedRecovery {
    /// Left in place; tried again the next time the recorder starts.
    WillRetry,
    /// Moved to [`UNSAVED_RECORDINGS_DIR`] after too many failures; not tried again.
    SetAside(PathBuf),
}

/// Decides whether a recording that failed to save is worth another try. Without a limit a
/// recording with damaged data was muxed again (and reported as an error) on every start,
/// for ever.
fn note_failed_recovery(spill_path: &Path, environmental: bool) -> FailedRecovery {
    if environmental {
        return FailedRecovery::WillRetry;
    }
    if record_spill_failure(spill_path) < MAX_SPILL_RECOVERY_ATTEMPTS {
        return FailedRecovery::WillRetry;
    }
    match set_spill_aside(spill_path) {
        Ok(kept) => FailedRecovery::SetAside(kept),
        Err(e) => {
            tracing::warn!(
                "Could not set aside unsaveable recording {}: {e:#}",
                spill_path.display()
            );
            FailedRecovery::WillRetry
        }
    }
}

/// Saves a manual-recording spill as one clip, or as several when the recording changed
/// resolution, codec or HDR state part-way (the muxer ends a file there). Returns the first
/// clip saved by this call. On an error the spill is left for a retry, which continues
/// after the parts that are already saved.
fn execute_spill_save_job(
    spill_path: &Path,
    gop_count: usize,
    game_name: &str,
    game_exe: &str,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui_notifier: &UiNotifier,
) -> Result<(String, PathBuf, u64)> {
    let mut saved_gops = read_spill_progress(spill_path).min(gop_count);
    let mut first: Option<(String, PathBuf, u64)> = None;

    while saved_gops < gop_count {
        let skip = saved_gops;
        let clip_id = Uuid::new_v4().to_string();
        let (now, mp4_path) = build_unique_clip_dest(&clip_id, game_name, cfg)?;
        // `take`: recovery passes the number of intact records so a spill cut short by a
        // crash still yields everything recorded before the damaged tail.
        let mux = mux_gop_reader_to_mp4(
            gop_count - skip,
            || Ok(GopSpillIter::open_skipping(spill_path, skip)?.take(gop_count - skip)),
            cfg.audio.aac_bitrate_kbps,
            &mp4_path,
        )
        .context(SpillSaveStage::Mux)?;
        let muxed = mux.gops_muxed.max(1);
        let written_mp4 = mp4_path.clone();
        match finalize_saved_clip(
            clip_id,
            now,
            mp4_path,
            mux,
            game_name,
            game_exe,
            cfg,
            paths,
            ui_notifier,
        ) {
            Ok(saved) => {
                make_room_after_save(cfg, paths, &saved.0, None);
                saved_gops += muxed;
                // Also after the last part: if the caller then cannot remove the spill,
                // the next start sees that everything in it is saved already.
                write_spill_progress(spill_path, saved_gops);
                first.get_or_insert(saved);
            }
            Err(e) => {
                // The spill is kept and this part will be muxed again, so drop the
                // uncatalogued MP4 instead of leaving a full-size orphan on every retry.
                let _ = std::fs::remove_file(&written_mp4);
                return Err(e.context(SpillSaveStage::Finalize));
            }
        }
    }
    first.ok_or_else(|| anyhow!("This recording was already saved"))
}

/// Marks the error that stands for a panic while a finished clip was being added to the
/// library. Find it with `err.downcast_ref::<ClipSaveCrashed>()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClipSaveCrashed;

impl std::fmt::Display for ClipSaveCrashed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("adding the clip to the library stopped unexpectedly")
    }
}

/// Opens the library and runs `insert` (which adds clip `clip_id`). A panic in either
/// comes back as an error marked [`ClipSaveCrashed`], with the clip's row taken out again
/// in case it had been written: the caller then handles it like any failed save (drops
/// the MP4, keeps the recording, tries again later) and gets neither a file the library
/// does not know nor, on the next attempt, the same clip twice.
fn add_clip_to_library(
    db_file: &Path,
    clip_id: &str,
    insert: impl FnOnce(&ClipCatalog) -> Result<()>,
) -> Result<ClipCatalog> {
    let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = ClipCatalog::open(db_file)?;
        insert(&catalog)?;
        Ok(catalog)
    }));
    match attempt {
        Ok(result) => result,
        Err(payload) => {
            // Whatever crashed above may crash here again; that must not get out either.
            let _ = std::panic::catch_unwind(|| {
                if let Ok(catalog) = ClipCatalog::open(db_file) {
                    let _ = catalog.delete_clip(clip_id, false);
                }
            });
            Err(anyhow!("{}", panic_text(payload.as_ref())).context(ClipSaveCrashed))
        }
    }
}

/// Deletes the oldest unstarred clips when the library is over its storage cap, never the
/// clip `clip_id` that was just saved, and drops entries whose file is gone. `announce`:
/// whom to tell when entries went (or may have gone: the tidying stopped half-way), so
/// that a Library already showing the new clip is read again; `None` when the clip has
/// not been announced yet.
///
/// A courtesy to the clip that was saved: its errors were always ignored, and a crash in it
/// must not turn a saved clip into a failed save.
fn make_room_after_save(
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    clip_id: &str,
    announce: Option<&UiNotifier>,
) {
    let started = Instant::now();
    let tidied = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ClipCatalog::open(&paths.db_file)?
            .tidy_to_cap_keeping(cfg.buffer.max_unstarred_storage_gb, Some(clip_id))
    }));
    // How many entries went; 0 for "not known", `None` for "none, nothing to say".
    let removed = match tidied {
        Ok(Ok(tidied)) if tidied.changed_the_library() => {
            tracing::info!(
                "After clip {clip_id}: {} old clip(s) deleted for the storage cap, {} entr(ies) without a file dropped",
                tidied.pruned,
                tidied.missing
            );
            Some(tidied.missing + tidied.pruned)
        }
        Ok(Ok(_)) => None,
        // Stopped half-way. Entries whose file is gone may be out of the library already
        // (that step is finished before the storage cap is looked at), so the Library is
        // still told to read its list again.
        Ok(Err(e)) => {
            tracing::warn!("Could not check the storage cap after clip {clip_id}: {e:#}");
            Some(0)
        }
        Err(_) => {
            tracing::error!("Pruning the library crashed after clip {clip_id} was saved; the clip is kept");
            Some(0)
        }
    };
    if let (Some(removed), Some(ui)) = (removed, announce) {
        ui.notify(DaemonUiEvent::LibraryChanged { removed });
    }
    // Normally a few milliseconds. Long when a drive that holds clips is slow to answer.
    let took = started.elapsed();
    if took >= Duration::from_millis(250) {
        tracing::info!(
            "Checking the library against the storage cap took {} ms",
            took.as_millis()
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_saved_clip(
    clip_id: String,
    now: chrono::DateTime<Utc>,
    mp4_path: PathBuf,
    mux: lumaclip_buffer::MuxResult,
    game_name: &str,
    game_exe: &str,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui_notifier: &UiNotifier,
) -> Result<(String, PathBuf, u64)> {
    let duration_ms = mux.duration_ms;
    let timings = mux.timings;
    let file_mb = mux.file_size_bytes as f64 / 1_000_000.0;
    let library_started = Instant::now();

    // Optimistic Library insert: persist clip immediately after MP4 muxing without blocking on FFmpeg thumbnail!
    let record = ClipRecord {
        id: clip_id.clone(),
        // Shown to the user, so local time (`created_at` stays UTC for ordering).
        title: format!(
            "{game_name} — {}",
            now.with_timezone(&chrono::Local).format("%b %d %H:%M")
        ),
        game_name: game_name.to_string(),
        game_exe: game_exe.to_string(),
        file_path: mp4_path.clone(),
        thumbnail_path: None,
        created_at: now,
        duration_ms: mux.duration_ms,
        width: mux.width,
        height: mux.height,
        fps: mux.fps,
        codec: mux.codec.into(),
        is_hdr: mux.is_hdr,
        hdr_stats: mux.hdr_stats,
        mastering_display: mux.mastering_display,
        file_size_bytes: mux.file_size_bytes,
        starred: false,
        tracks: mux.tracks,
        markers: mux.markers,
        nit_timeline: mux.nit_timeline,
        uploads: Vec::new(),
    };

    // The clip is saved once it is in the library. Making room for it is the caller's
    // next step ([`make_room_after_save`]), after it has said so where someone is waiting.
    drop(add_clip_to_library(&paths.db_file, &clip_id, |catalog| {
        catalog.insert_clip(&record)
    })?);
    // Where the time of the pass that wrote this file went: reading the footage back,
    // writing the file, the drive confirming it, the file getting its name (slow only when
    // a scanner holds the new file), the library. On a slow drive writing and confirming
    // are nearly all of it. A pass that was thrown away (the footage changes format
    // part-way, or a first try failed) is not in these figures; it is in the total that
    // the "Saved replay" line gives.
    tracing::info!(
        "Clip {clip_id}: {file_mb:.0} MB, {:.1} s of footage; read {} ms, written {} ms, drive flush {} ms, named {} ms, library {} ms",
        duration_ms as f64 / 1000.0,
        timings.scan.as_millis(),
        timings.write.as_millis(),
        timings.flush.as_millis(),
        timings.rename.as_millis(),
        library_started.elapsed().as_millis()
    );

    // Generate WebP thumbnail asynchronously and emit ThumbnailReady when done.
    let thumb_clip_id = clip_id.clone();
    let thumb_mp4 = mp4_path.clone();
    let thumb_path = paths.thumbnails_dir.join(format!("{clip_id}.webp"));
    let db_file = paths.db_file.clone();
    let ffmpeg_override = cfg.ffmpeg_path.clone();
    let is_hdr = mux.is_hdr;
    let max_cll = mux.hdr_stats.max_cll;
    let ui_thumb = ui_notifier.clone();
    let _ = thread::Builder::new()
        .name("lumaclip-thumb-gen".into())
        .spawn(move || {
            if generate_tonemapped_thumbnail(
                &thumb_mp4,
                &thumb_path,
                duration_ms,
                is_hdr,
                max_cll,
                ffmpeg_override.as_deref(),
            )
            .is_ok()
            {
                if let Ok(cat) = ClipCatalog::open(&db_file) {
                    if let Err(e) = cat.update_thumbnail_path(&thumb_clip_id, Some(&thumb_path)) {
                        tracing::warn!(
                            "Failed to update thumbnail_path for {thumb_clip_id}: {e:#}"
                        );
                    }
                }
                ui_thumb.notify(DaemonUiEvent::ThumbnailReady {
                    clip_id: thumb_clip_id,
                    thumbnail_path: thumb_path.to_string_lossy().into_owned(),
                });
            }
        });

    Ok((clip_id, mp4_path, duration_ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumaclip_core::LumaClipPaths;

    #[test]
    fn a_replay_spanning_a_format_change_keeps_the_newest_part() {
        // Eight GOPs; the stream changes format after GOP 3 and again after GOP 5. The
        // (fake) muxer takes GOPs up to the next change, like the real one.
        let run_end = |start: usize| if start < 3 { 3 } else if start < 5 { 5 } else { 8 };
        let mut calls = Vec::new();
        let res = mux_newest_run(
            8,
            |start| {
                calls.push(start);
                Ok((start, run_end(start) - start))
            },
            |r| r.1,
        )
        .unwrap();
        assert_eq!(calls, vec![0, 3, 5]);
        assert_eq!(res, (5, 3), "the file holds GOPs 5..8, the newest footage");

        // The usual case is one pass.
        let mut passes = 0;
        mux_newest_run(4, |_| { passes += 1; Ok(4usize) }, |n| *n).unwrap();
        assert_eq!(passes, 1);
        // A muxer that takes nothing cannot loop forever.
        mux_newest_run(4, |_| Ok(0usize), |n| *n).unwrap();
        // An error is passed on.
        assert!(mux_newest_run(4, |_| Err::<usize, _>(anyhow!("disk")), |n| *n).is_err());
    }

    #[test]
    fn a_capture_outage_ends_the_open_gop_where_the_picture_stopped() {
        // Normal 60 fps pacing, and a short hiccup: keep going.
        assert_eq!(capture_gap_seal_end(1_000_000, 16_667, 1_016_667), None);
        assert_eq!(capture_gap_seal_end(1_000_000, 16_667, 2_500_000), None);
        // Frames resume 30 s later: the GOP ends right after its last frame.
        assert_eq!(capture_gap_seal_end(1_000_000, 16_667, 31_000_000), Some(1_016_667));
    }

    #[test]
    fn an_unsaveable_recording_is_set_aside_after_three_separate_failures() {
        let dir = std::env::temp_dir().join(format!("lumaclip_spill_cap_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let spill = dir.join("manual_bad.luma");
        std::fs::write(&spill, b"footage").unwrap();
        write_spill_progress(&spill, 2);
        let failures = spill_failures_path(&spill);
        // Pretend the last counted failure was on an earlier occasion.
        let backdate = |path: &Path| {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
                .unwrap();
        };

        // A full disk or an unplugged drive is not the recording's fault: never counted.
        for _ in 0..10 {
            assert_eq!(note_failed_recovery(&spill, true), FailedRecovery::WillRetry);
        }
        assert!(!failures.exists());

        // First failure, then two more restarts within the same minute: one occasion.
        for _ in 0..3 {
            assert_eq!(note_failed_recovery(&spill, false), FailedRecovery::WillRetry);
        }
        assert_eq!(std::fs::read_to_string(&failures).unwrap(), "1");

        backdate(&failures);
        assert_eq!(note_failed_recovery(&spill, false), FailedRecovery::WillRetry);
        assert_eq!(std::fs::read_to_string(&failures).unwrap(), "2");

        backdate(&failures);
        let kept = dir.join(UNSAVED_RECORDINGS_DIR).join("manual_bad.luma");
        assert_eq!(note_failed_recovery(&spill, false), FailedRecovery::SetAside(kept.clone()));
        // Nothing is deleted: the footage and its progress note moved together.
        assert_eq!(std::fs::read(&kept).unwrap(), b"footage");
        assert_eq!(read_spill_progress(&kept), 2);
        assert!(!spill.exists() && !failures.exists() && !spill_progress_path(&spill).exists());
        // And it is no longer picked up as a recording waiting to be saved.
        assert!(find_orphaned_manual_spills(&dir, Duration::ZERO).is_empty());

        assert!(dir.join(UNSAVED_RECORDINGS_DIR).join("README.txt").exists());

        // A note dated in the future (clock set back) does not let quick restarts count.
        let skewed = dir.join("manual_skew.luma");
        std::fs::write(&skewed, b"x").unwrap();
        assert_eq!(note_failed_recovery(&skewed, false), FailedRecovery::WillRetry);
        std::fs::File::options()
            .write(true)
            .open(spill_failures_path(&skewed))
            .unwrap()
            .set_modified(std::time::SystemTime::now() + Duration::from_secs(86_400))
            .unwrap();
        for _ in 0..5 {
            assert_eq!(note_failed_recovery(&skewed, false), FailedRecovery::WillRetry);
        }
        assert_eq!(std::fs::read_to_string(spill_failures_path(&skewed)).unwrap(), "1");

        // A saved recording leaves no failure note behind.
        let ok = dir.join("manual_ok.luma");
        std::fs::write(&ok, b"x").unwrap();
        assert_eq!(note_failed_recovery(&ok, false), FailedRecovery::WillRetry);
        assert!(spill_failures_path(&ok).exists(), "the failure was noted");
        remove_spill_and_progress(&ok);
        assert!(!spill_failures_path(&ok).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failures_caused_by_the_pc_are_told_apart_from_a_damaged_recording() {
        assert_eq!(next_failure_count(0, None), 1);
        assert_eq!(next_failure_count(1, Some(Duration::from_secs(30))), 1);
        assert_eq!(next_failure_count(1, Some(SPILL_FAILURE_SPACING)), 2);
        assert_eq!(next_failure_count(2, None), 3);

        let mux = |e: anyhow::Error| e.context(SpillSaveStage::Mux);
        let os = |code: i32| anyhow::Error::from(std::io::Error::from_raw_os_error(code));

        // The muxer rejected the data: the recording's fault.
        assert!(failure_is_the_recordings_fault(&mux(anyhow!("GOP 7 has no sequence header"))));
        let eof = std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "short record");
        assert!(failure_is_the_recordings_fault(&mux(anyhow::Error::from(eof))));

        // A file operation failed while writing the MP4: disk full, drive gone, access
        // denied, file held by a scanner, a failing device. Not the recording's fault.
        for code in [112, 3, 5, 32, 1117] {
            assert!(
                !failure_is_the_recordings_fault(&mux(os(code).context("Failed to flush MP4 to disk"))),
                "os error {code}"
            );
        }
        // After the MP4 was written (catalogue, thumbnail), whatever the message says.
        let finalize = anyhow!("database is locked").context(SpillSaveStage::Finalize);
        assert!(!failure_is_the_recordings_fault(&finalize));
        // Before muxing even started (the clips folder could not be created).
        assert!(!failure_is_the_recordings_fault(&os(3)));
        assert!(!failure_is_the_recordings_fault(&anyhow!("anything else")));

        // The stage reads naturally in the message shown to the user.
        assert_eq!(
            format!("{:#}", mux(anyhow!("bad data"))),
            "writing the clip file: bad data"
        );
    }

    #[test]
    fn set_aside_recordings_are_found_next_to_the_cache_and_a_custom_ring_folder() {
        let (root, mut paths, mut cfg) = temp_paths("unsaved_list");
        let ring = root.join("custom-ring");
        std::fs::create_dir_all(&ring).unwrap();
        paths.cache_dir = root.join("cache");
        std::fs::create_dir_all(&paths.cache_dir).unwrap();
        cfg.buffer.ring_dir = Some(ring.clone());

        // Nothing set aside (the folders do not even exist): an empty answer, no error.
        assert_eq!(list_unsaved_recordings(&cfg, &paths), UnsavedRecordings::default());

        // One recording set aside by the real code path in each place.
        for (dir, name, bytes) in [(&paths.cache_dir, "manual_a.luma", 5usize), (&ring, "manual_b.luma", 7)] {
            let spill = dir.join(name);
            std::fs::write(&spill, vec![0u8; bytes]).unwrap();
            write_spill_progress(&spill, 1);
            set_spill_aside(&spill).unwrap();
        }
        let found = list_unsaved_recordings(&cfg, &paths);
        // The progress notes and the README are not recordings.
        assert_eq!(found.count, 2);
        assert_eq!(found.total_bytes, 12);
        assert_eq!(
            found.folders,
            vec![
                paths.cache_dir.join(UNSAVED_RECORDINGS_DIR),
                ring.join(UNSAVED_RECORDINGS_DIR)
            ]
        );

        // The ring folder being the cache folder is not counted twice.
        cfg.buffer.ring_dir = Some(paths.cache_dir.clone());
        assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 1);

        // The buffer folder was changed after a recording was set aside in the old one:
        // it is still found, because that folder was remembered (once, however often).
        let old_folder = ring.join(UNSAVED_RECORDINGS_DIR);
        remember_unsaved_folder(&paths.cache_dir, &old_folder);
        remember_unsaved_folder(&paths.cache_dir, &old_folder);
        remember_unsaved_folder(&paths.cache_dir, &paths.cache_dir.join(UNSAVED_RECORDINGS_DIR));
        assert_eq!(remembered_unsaved_folders(&paths.cache_dir), vec![old_folder.clone()]);
        cfg.buffer.ring_dir = Some(root.join("new-ring"));
        let found = list_unsaved_recordings(&cfg, &paths);
        assert_eq!((found.count, found.total_bytes), (2, 12));
        assert!(found.folders.contains(&old_folder));
        // Still listed once when the old folder is configured again.
        cfg.buffer.ring_dir = Some(ring.clone());
        assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_crash_while_recovering_one_recording_does_not_stop_the_others() {
        let (root, paths, cfg) = temp_paths("spill_crash");
        let first = root.join("manual_aaaa.luma");
        let second = root.join("manual_bbbb.luma");
        std::fs::write(&first, b"damaged").unwrap();
        std::fs::write(&second, b"fine").unwrap();
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let ui = UiNotifier::new(Some(ui_tx));

        let mut seen = Vec::new();
        recover_spills_at_startup(
            &[first.clone(), second.clone()],
            &cfg,
            &paths,
            &ui,
            |spill| {
                seen.push(spill.to_path_buf());
                if spill == first {
                    panic!("muxer hit damaged data");
                }
                SpillRecovery::Saved
            },
        );
        assert_eq!(seen, vec![first.clone(), second.clone()], "the second one got its turn");
        // The crash is reported, and counted against the recording (a disk problem is not).
        match ui_rx.try_recv().unwrap() {
            DaemonUiEvent::PipelineError { message } => {
                assert!(message.contains("stopped unexpectedly"), "{message}");
                assert!(message.contains("muxer hit damaged data"), "{message}");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(spill_failures_path(&first).exists(), "the crash counts as a failed attempt");
        assert!(!spill_failures_path(&second).exists());
        assert!(first.exists(), "nothing is deleted");

        // A panic with a formatted message is described too.
        let text = match contain_recovery_panic(|| panic!("part {} of {}", 3, 9)) {
            SpillRecovery::Failed { error, crashed } => {
                assert!(crashed);
                format!("{error:#}")
            }
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert!(text.contains("part 3 of 9"), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_crash_while_adding_a_clip_to_the_library_is_an_error_that_leaves_no_entry() {
        let (root, paths, _cfg) = temp_paths("library_crash");
        let clip = |id: &str| ClipRecord {
            id: id.into(),
            title: "t".into(),
            game_name: "g".into(),
            game_exe: "g.exe".into(),
            file_path: root.join(format!("{id}.mp4")),
            thumbnail_path: None,
            created_at: Utc::now(),
            duration_ms: 1000,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: lumaclip_core::ClipCodec::Hevc10Bit,
            is_hdr: false,
            hdr_stats: HdrLightStats::default(),
            mastering_display: None,
            file_size_bytes: 3,
            starred: false,
            tracks: Vec::new(),
            markers: Vec::new(),
            nit_timeline: Vec::new(),
            uploads: Vec::new(),
        };
        let listed = |id: &str| {
            ClipCatalog::open(&paths.db_file).unwrap().get_clip(id).unwrap().is_some()
        };

        // The crash comes after the row was written: the row is taken out again.
        let err = add_clip_to_library(&paths.db_file, "crashed", |catalog| {
            catalog.insert_clip(&clip("crashed"))?;
            panic!("right after the insert");
        })
        .err()
        .expect("a crash is reported as an error");
        assert!(err.downcast_ref::<ClipSaveCrashed>().is_some(), "{err:#}");
        assert!(format!("{err:#}").contains("right after the insert"), "{err:#}");
        assert!(!listed("crashed"), "no entry for a clip that will be saved again");
        // As the save job hands it on, it is still a crash and is not blamed on the disk.
        let err = err.context(SpillSaveStage::Finalize);
        assert!(err.downcast_ref::<ClipSaveCrashed>().is_some());

        // A crash before anything was written, and an ordinary error: reported, no entry,
        // and only the first is a crash.
        let err = add_clip_to_library(&paths.db_file, "early", |_| panic!("before the insert"))
            .err()
            .unwrap();
        assert!(err.downcast_ref::<ClipSaveCrashed>().is_some());
        let err = add_clip_to_library(&paths.db_file, "refused", |_| Err(anyhow!("database is locked")))
            .err()
            .unwrap();
        assert!(err.downcast_ref::<ClipSaveCrashed>().is_none(), "{err:#}");
        assert!(!listed("early") && !listed("refused"));

        // Nothing goes wrong: the clip is in the library.
        add_clip_to_library(&paths.db_file, "saved", |catalog| catalog.insert_clip(&clip("saved")))
            .unwrap();
        assert!(listed("saved"));
        let _ = std::fs::remove_dir_all(&root);
    }

    // Windows byte-range locks are mandatory: a second handle's reads really fail.
    #[cfg(windows)]
    #[test]
    fn a_left_over_recording_that_cannot_be_read_is_kept_and_reported() {
        let (root, paths, cfg) = temp_paths("spill_locked");
        let spill = root.join("manual_aaaa.luma");
        // Not a recording at all: once it can be read, recovery finds nothing in it and
        // removes it. While it cannot be read, that must not be concluded.
        std::fs::write(&spill, b"no footage in here").unwrap();
        let holder = std::fs::OpenOptions::new().read(true).write(true).open(&spill).unwrap();
        holder.lock().unwrap();

        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let ui = UiNotifier::new(Some(ui_tx));
        match recover_one_spill(&spill, &cfg, &paths, &ui, true) {
            SpillRecovery::Failed { error, crashed } => {
                assert!(!crashed);
                assert!(!failure_is_the_recordings_fault(&error), "{error:#}");
                assert!(save_failure_is_environmental(&error, &spill, &cfg));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(spill.exists(), "kept: nothing is known about what is in it");

        // The recovery pass at start says so, and counts the occasion.
        recover_spills_at_startup(&[spill.clone()], &cfg, &paths, &ui, |path| {
            recover_one_spill(path, &cfg, &paths, &ui, true)
        });
        match ui_rx.try_recv().unwrap() {
            DaemonUiEvent::PipelineError { message } => {
                assert!(message.contains("could not be recovered yet"), "{message}");
                assert!(message.contains("reading the recording"), "{message}");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(spill.exists());
        // One occasion on which it could not be read. After three it is set aside (kept)
        // rather than reported at every start for ever.
        assert_eq!(std::fs::read_to_string(spill_failures_path(&spill)).unwrap(), "1");

        holder.unlock().unwrap();
        drop(holder);
        assert!(matches!(
            recover_one_spill(&spill, &cfg, &paths, &ui, true),
            SpillRecovery::Discarded
        ));
        assert!(!spill.exists(), "readable now, and there really is nothing in it");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn what_comes_before_an_unreadable_stretch_is_saved_and_the_recording_kept() {
        let (root, _paths, _cfg) = temp_paths("spill_badpart");
        let spill = root.join("manual_aaaa.luma");
        std::fs::write(&spill, b"stands in for a recording").unwrap();
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let ui = UiNotifier::new(Some(ui_tx));
        let unreadable_after = |readable: usize| {
            Ok(SpillScan {
                readable,
                read_failure: Some(
                    anyhow::Error::new(std::io::Error::other("bad sector")).context(SpillReadFailure),
                ),
            })
        };
        let readable_to = |readable: usize| {
            Ok(SpillScan {
                readable,
                read_failure: None,
            })
        };
        let saved_clip = || Ok(("clip".to_string(), root.join("clip.mp4"), 1_000u64));
        let saves = std::cell::RefCell::new(Vec::new());
        let save = |gop_count: usize| {
            saves.borrow_mut().push(gop_count);
            saved_clip()
        };
        let expect_read_failure = |outcome: SpillRecovery| match outcome {
            SpillRecovery::Failed { error, crashed } => {
                assert!(!crashed);
                assert!(error.downcast_ref::<SpillReadFailure>().is_some(), "{error:#}");
                format!("{error:#}")
            }
            other => panic!("unexpected outcome: {other:?}"),
        };

        // Two parts can be read, then the disk gives up: those two are saved, the file
        // stays, and the note says how far the saved part goes.
        let text = expect_read_failure(recover_scanned_spill(&spill, unreadable_after(2), &ui, true, save));
        assert!(text.contains("the part before the unreadable stretch was saved as a clip"), "{text}");
        assert_eq!(*saves.borrow(), vec![2]);
        assert_eq!(read_spill_progress(&spill), 2);
        assert!(spill.exists());
        assert!(matches!(ui_rx.try_recv().unwrap(), DaemonUiEvent::ReplaySaved { .. }));

        // The next start finds the same: nothing is saved twice, nothing is deleted.
        let text = expect_read_failure(recover_scanned_spill(&spill, unreadable_after(2), &ui, true, save));
        assert!(!text.contains("was saved as a clip"), "{text}");
        assert_eq!(*saves.borrow(), vec![2]);
        assert!(spill.exists() && ui_rx.try_recv().is_err());

        // Even when nothing at all precedes the unreadable stretch, the file is not
        // discarded as empty.
        let fresh = root.join("manual_bbbb.luma");
        std::fs::write(&fresh, b"x").unwrap();
        expect_read_failure(recover_scanned_spill(&fresh, unreadable_after(0), &ui, true, save));
        assert!(fresh.exists());
        assert_eq!(*saves.borrow(), vec![2]);

        // The readable part fails to save: the read failure is still what is reported.
        expect_read_failure(recover_scanned_spill(&fresh, unreadable_after(3), &ui, true, |_| {
            Err(anyhow!("clips drive is full"))
        }));
        assert!(fresh.exists());
        assert_eq!(read_spill_progress(&fresh), 0);

        // Later the whole file can be read: the rest is saved (the save job continues
        // after the progress note) and the recording is done with.
        assert!(matches!(
            recover_scanned_spill(&spill, readable_to(5), &ui, true, save),
            SpillRecovery::Saved
        ));
        assert_eq!(*saves.borrow(), vec![2, 5]);
        assert!(!spill.exists() && !spill_progress_path(&spill).exists());

        // A set-aside recording (`false`) whose every readable part is saved is done with
        // too; one with fewer readable parts than were saved from it is kept.
        let aside = root.join("manual_cccc.luma");
        std::fs::write(&aside, b"x").unwrap();
        write_spill_progress(&aside, 4);
        match recover_scanned_spill(&aside, readable_to(3), &ui, false, save) {
            SpillRecovery::Failed { error, .. } => {
                assert!(format!("{error:#}").contains("fewer parts"), "{error:#}");
                assert!(failure_is_the_recordings_fault(&error));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(aside.exists());
        assert!(matches!(
            recover_scanned_spill(&aside, readable_to(4), &ui, false, save),
            SpillRecovery::Discarded
        ));
        assert!(!aside.exists() && !spill_progress_path(&aside).exists());
        assert_eq!(*saves.borrow(), vec![2, 5], "neither was saved again");

        // The file cannot even be opened: kept, and it is a read failure too.
        expect_read_failure(recover_scanned_spill(
            &fresh,
            Err(anyhow::Error::new(std::io::Error::other("sharing violation"))),
            &ui,
            true,
            save,
        ));
        assert!(fresh.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Another program holds the file without allowing it to be deleted.
    #[cfg(windows)]
    #[test]
    fn a_saved_recording_that_cannot_be_removed_keeps_its_notes_and_is_not_saved_again() {
        use std::os::windows::fs::OpenOptionsExt;
        let (root, _paths, _cfg) = temp_paths("spill_undeletable");
        let spill = root.join("manual_aaaa.luma");
        std::fs::write(&spill, b"stands in for a recording").unwrap();
        let (ui_tx, _ui_rx) = std::sync::mpsc::channel();
        let ui = UiNotifier::new(Some(ui_tx));
        let saves = std::cell::Cell::new(0);
        // What the real save job does: save, and note that all three parts are saved.
        let save = |gop_count: usize| {
            saves.set(saves.get() + 1);
            write_spill_progress(&spill, gop_count);
            Ok(("clip".to_string(), root.join("clip.mp4"), 1_000u64))
        };
        let whole = || {
            Ok(SpillScan {
                readable: 3,
                read_failure: None,
            })
        };

        const FILE_SHARE_READ: u32 = 1; // no FILE_SHARE_DELETE
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&spill)
            .unwrap();
        assert!(matches!(
            recover_scanned_spill(&spill, whole(), &ui, true, save),
            SpillRecovery::Saved
        ));
        assert!(spill.exists(), "could not be removed while it is held");
        assert_eq!(read_spill_progress(&spill), 3, "so the note that it is saved stays");

        // The next start: nothing left to save, and now it can be removed.
        drop(holder);
        assert!(matches!(
            recover_scanned_spill(&spill, whole(), &ui, true, save),
            SpillRecovery::Discarded
        ));
        assert_eq!(saves.get(), 1, "saved once");
        assert!(!spill.exists() && !spill_progress_path(&spill).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_recording_that_stays_unreadable_is_set_aside_with_its_saved_part_named() {
        let (root, paths, cfg) = temp_paths("spill_unreadable_cap");
        let spill = root.join("manual_aaaa.luma");
        std::fs::write(&spill, b"stands in for a recording").unwrap();
        write_spill_progress(&spill, 2); // its readable part was saved on an earlier start
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let ui = UiNotifier::new(Some(ui_tx));
        let unreadable = || SpillRecovery::Failed {
            error: anyhow::Error::new(std::io::Error::other("bad sector"))
                .context(SpillReadFailure)
                .context(SpillSaveStage::Read),
            crashed: false,
        };
        let backdate = |path: &Path| {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
                .unwrap();
        };
        let message = || match ui_rx.try_recv().unwrap() {
            DaemonUiEvent::PipelineError { message } => message,
            other => panic!("unexpected event: {other:?}"),
        };

        note_unsaved_tried_by(&paths.cache_dir, APP_VERSION);
        for occasion in 1..MAX_SPILL_RECOVERY_ATTEMPTS {
            recover_spills_at_startup(&[spill.clone()], &cfg, &paths, &ui, |_| unreadable());
            assert!(message().contains("could not be recovered yet"));
            assert_eq!(
                std::fs::read_to_string(spill_failures_path(&spill)).unwrap(),
                occasion.to_string()
            );
            backdate(&spill_failures_path(&spill));
        }
        recover_spills_at_startup(&[spill.clone()], &cfg, &paths, &ui, |_| unreadable());
        let kept = root.join(UNSAVED_RECORDINGS_DIR).join("manual_aaaa.luma");
        assert!(kept.exists() && !spill.exists(), "set aside, not deleted");
        assert_eq!(read_spill_progress(&kept), 2, "a later try continues after the saved part");
        assert_eq!(
            unsaved_tried_by(&paths.cache_dir),
            None,
            "this version is no longer done: later starts try the unreadable one again"
        );
        let text = message();
        assert!(text.contains("Only part of an earlier recording could be saved"), "{text}");
        assert!(text.contains("kept, not deleted"), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_new_version_tries_the_set_aside_recordings_once() {
        let (root, paths, cfg) = temp_paths("retry_version");
        let ui = || UiNotifier::new(None);
        let try_as = |version: &'static str| {
            retry_unsaved_after_update(cfg.clone(), paths.clone(), ui(), version)
                .map(|worker| worker.join().unwrap())
                .is_some()
        };
        // Nothing set aside: nothing happens and nothing is noted.
        assert!(!try_as("1.0.0"));
        assert_eq!(unsaved_tried_by(&paths.cache_dir), None);

        let spill = root.join("manual_aaaa.luma");
        std::fs::write(&spill, b"cannot be read as a recording").unwrap();
        let kept = set_spill_aside(&spill).unwrap();
        assert_eq!(unsaved_tried_by(&paths.cache_dir), None);

        // Not tried by any version yet: tried once. It has no footage, which is about the
        // recording, so that was a fair try.
        assert!(try_as("1.0.0"));
        assert_eq!(unsaved_tried_by(&paths.cache_dir).as_deref(), Some("1.0.0"));
        assert!(kept.exists(), "still not saveable: kept where it was");
        // The same version does not try again on the next start...
        assert!(!try_as("1.0.0"));
        // ...the next version does, once.
        assert!(try_as("1.1.0"));
        assert_eq!(unsaved_tried_by(&paths.cache_dir).as_deref(), Some("1.1.0"));
        assert!(!try_as("1.1.0"));
        assert!(kept.exists());

        // A try that fails for a reason outside the recording does not use up the
        // version's turn: here the file cannot be read (Windows: locked by another handle).
        #[cfg(windows)]
        {
            let note = paths.cache_dir.join(UNSAVED_TRIED_BY_FILE);
            // Pretend the last try was on an earlier occasion.
            let backdate = || {
                std::fs::File::options()
                    .write(true)
                    .open(&note)
                    .unwrap()
                    .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
                    .unwrap();
            };
            let holder = std::fs::OpenOptions::new().read(true).write(true).open(&kept).unwrap();
            holder.lock().unwrap();
            assert!(try_as("1.2.0"));
            assert_eq!(unsaved_tried_by(&paths.cache_dir), None, "1.2.0 is not done");
            assert!(matches!(
                unsaved_postponed_tries(&paths.cache_dir, "1.2.0"),
                Some((1, Some(_)))
            ));
            // Not again within minutes (the recorder can restart several times a minute)...
            assert!(!try_as("1.2.0"));
            // ...but on a later occasion, and then it can be read: a fair try, done.
            backdate();
            holder.unlock().unwrap();
            assert!(try_as("1.2.0"));
            assert_eq!(unsaved_tried_by(&paths.cache_dir).as_deref(), Some("1.2.0"));
            assert!(!try_as("1.2.0"));

            // A file that never becomes readable does not make every start try for ever.
            holder.lock().unwrap();
            for tries in 1..MAX_POSTPONED_UNSAVED_RETRIES {
                assert!(try_as("1.3.0"));
                assert!(matches!(
                    unsaved_postponed_tries(&paths.cache_dir, "1.3.0"),
                    Some((n, _)) if n == tries
                ));
                backdate();
            }
            assert!(try_as("1.3.0"));
            assert_eq!(unsaved_tried_by(&paths.cache_dir).as_deref(), Some("1.3.0"));
            backdate();
            assert!(!try_as("1.3.0"));
            holder.unlock().unwrap();
            drop(holder);
            assert!(kept.exists(), "never deleted along the way");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn set_aside_recordings_can_be_tried_again_where_they_lie() {
        let (root, paths, mut cfg) = temp_paths("spill_retry");
        let ring = root.join("ring-folder");
        std::fs::create_dir_all(&ring).unwrap();
        cfg.buffer.ring_dir = Some(ring.clone());
        let in_cache = root.join("manual_aaaa.luma");
        let in_ring = ring.join("manual_bbbb.luma");
        let crashing = ring.join("manual_cccc.luma");
        for spill in [&in_cache, &in_ring, &crashing] {
            std::fs::write(spill, b"recording").unwrap();
        }
        let kept_cache = set_spill_aside(&in_cache).unwrap();
        let kept_ring = set_spill_aside(&in_ring).unwrap();
        let kept_crashing = set_spill_aside(&crashing).unwrap();
        assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 3);

        // One saves, one fails again, one crashes the saver: all three are attempted, the
        // failures stay where they are and are not counted towards anything.
        let outcome = retry_unsaved_recordings_with(&cfg, &paths, |spill| {
            if spill == kept_cache {
                remove_spill_and_progress(spill);
                SpillRecovery::Saved
            } else if spill == kept_ring {
                SpillRecovery::Failed {
                    error: anyhow!("clips drive is full"),
                    crashed: false,
                }
            } else {
                panic!("damaged")
            }
        });
        assert_eq!((outcome.saved, outcome.failed, outcome.discarded), (1, 2, 0));
        assert!(outcome.last_error.is_some());
        assert!(!kept_cache.exists());
        assert!(kept_ring.exists() && kept_crashing.exists(), "failed ones are kept in place");
        assert!(!spill_failures_path(&kept_ring).exists(), "a retry on request is not counted");
        // The emptied folder is tidied away, the one still in use keeps its note.
        assert!(!kept_cache.parent().unwrap().exists());
        assert!(kept_ring.parent().unwrap().join("README.txt").exists());
        assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 2);

        // The real saver on files it cannot read anything from (damaged, or a read error):
        // a set-aside recording is never deleted for that. The same file as a fresh
        // left-over, which never held more, is.
        let (ui_tx, _ui_rx) = std::sync::mpsc::channel();
        let ui = UiNotifier::new(Some(ui_tx));
        let outcome = retry_unsaved_recordings(&cfg, &paths, &ui);
        assert_eq!((outcome.saved, outcome.failed, outcome.discarded), (0, 2, 0));
        assert!(outcome.last_error.as_deref().unwrap().contains("no readable footage"));
        assert!(kept_ring.exists() && kept_crashing.exists(), "kept, as the user was told");
        assert_eq!(list_unsaved_recordings(&cfg, &paths).count, 2);

        // One that is being saved by another worker is left to it.
        let claim = SpillSaveClaim::try_claim(&kept_ring).unwrap();
        let outcome = retry_unsaved_recordings_with(&cfg, &paths, |_| SpillRecovery::Saved);
        assert_eq!((outcome.saved, outcome.failed), (1, 1));
        drop(claim);

        let fresh = root.join("manual_dddd.luma");
        std::fs::write(&fresh, b"recording").unwrap();
        assert!(matches!(
            recover_one_spill(&fresh, &cfg, &paths, &ui, true),
            SpillRecovery::Discarded
        ));
        assert!(!fresh.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn spill_save_progress_survives_a_failed_later_part() {
        let dir = std::env::temp_dir().join(format!("lumaclip_spill_prog_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let spill = dir.join("manual_abc.luma");
        std::fs::write(&spill, b"x").unwrap();

        assert_eq!(read_spill_progress(&spill), 0, "no note: nothing saved yet");
        write_spill_progress(&spill, 7);
        assert_eq!(read_spill_progress(&spill), 7);
        // The note must not look like a recording to the orphan scan.
        assert!(find_orphaned_manual_spills(&dir, Duration::ZERO)
            .iter()
            .all(|p| p == &spill));

        remove_spill_and_progress(&spill);
        assert!(!spill.exists() && !spill_progress_path(&spill).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recorder_handle_respects_replay_enabled_false_with_zero_threads() {
        let root = std::env::temp_dir().join(format!("lumaclip_w4_2_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let clips = root.join("Clips");
        std::fs::create_dir_all(&clips).unwrap();
        let paths = LumaClipPaths {
            config_dir: root.clone(),
            data_dir: root.clone(),
            cache_dir: root.clone(),
            default_clips_dir: clips.clone(),
            config_file: root.join("config.toml"),
            db_file: root.join("clips.db"),
            ring_file: root.join("ring.luma"),
            thumbnails_dir: root.join("thumbs"),
            previews_dir: root.join("previews"),
        };

        let mut cfg = AppConfig::default_with_clips_dir(clips);
        cfg.replay_enabled = false;

        let (tx, _rx) = std::sync::mpsc::channel();
        let rec = RecorderHandle::start(paths, cfg, Some(tx)).expect("start with replay_enabled=false");
        let tel = rec.telemetry_snapshot();
        assert_eq!(tel.state, RecorderState::Off);
        assert!(!tel.replay_enabled);
        assert_eq!(tel.width, 0);
        assert_eq!(tel.height, 0);
        assert_eq!(tel.buffered_secs, 0);

        let err = rec.save_replay_blocking(Some(5)).unwrap_err();
        assert!(err.to_string().contains("OFF"));
        assert!(rec.drop_marker(None).is_err());
        assert!(rec.toggle_manual_record().is_err());
        assert!(rec.set_paused(true).is_err());

        rec.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn game_only_standby_default_and_capture_test_clip_roundtrip() {
        let root = std::env::temp_dir().join(format!("lumaclip_w5_3_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let clips = root.join("Clips");
        std::fs::create_dir_all(&clips).unwrap();
        let paths = LumaClipPaths {
            config_dir: root.clone(),
            data_dir: root.clone(),
            cache_dir: root.clone(),
            default_clips_dir: clips.clone(),
            config_file: root.join("config.toml"),
            db_file: root.join("clips.db"),
            ring_file: root.join("ring.luma"),
            thumbnails_dir: root.join("thumbs"),
            previews_dir: root.join("previews"),
        };

        let mut cfg = AppConfig::default_with_clips_dir(clips);
        assert!(!cfg.video.allow_desktop_recording);
        assert_eq!(DaemonTelemetry::default().audio_peak_db, -96.0);

        cfg.buffer.storage_mode = RingStorageMode::RamOnly;
        cfg.buffer.replay_duration_secs = 5;

        // Verify PipelineCommand::CaptureTestClip & RecorderHandle::capture_test_clip_blocking
        // compile cleanly and behave as expected.
        let _capture_fn: fn(&RecorderHandle, u32) -> Result<(String, String)> =
            RecorderHandle::capture_test_clip_blocking;
        let (cmd_tx, cmd_rx) = bounded::<PipelineCommand>(2);
        let (reply_tx, _reply_rx) = bounded::<Result<(String, PathBuf)>>(1);
        cmd_tx
            .send(PipelineCommand::CaptureTestClip {
                secs: 3,
                reply: reply_tx,
            })
            .unwrap();
        assert!(matches!(
            cmd_rx.try_recv().unwrap(),
            PipelineCommand::CaptureTestClip { secs: 3, .. }
        ));

        // Without an NVIDIA GPU the pipeline thread cannot start; it now reports that honestly
        // (recorder OFF) instead of pretending to be armed, so the live part is skipped there.
        if GpuDeviceContext::create_nvidia().is_err() {
            eprintln!("skipping live standby roundtrip: no NVIDIA GPU in this session");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }

        let rec = RecorderHandle::start(paths, cfg.clone(), None).expect("start in standby");
        std::thread::sleep(Duration::from_millis(350));
        let tel = rec.telemetry_snapshot();
        assert!(tel.replay_enabled);
        if tel.active_game.is_none() {
            assert_eq!(tel.state, RecorderState::Idle);
            assert_eq!(tel.width, 0);
            assert_eq!(tel.height, 0);
            assert!(tel.active_audio_tracks.is_empty());
            assert_eq!(tel.audio_peak_db, -96.0);
        }

        // Probe whether DXGI desktop duplication is accessible in this session (sandboxed or
        // locked sessions return E_ACCESSDENIED 0x80070005). When accessible, run the full
        // live CaptureTestClip -> Standby roundtrip.
        let can_capture_desktop = GpuDeviceContext::create_nvidia()
            .and_then(|g| DxgiOutputCapturer::new(g, cfg.video.monitor_index, cfg.video.capture_cursor))
            .is_ok();
        if can_capture_desktop {
            let (clip_id, path_str) = rec
                .capture_test_clip_blocking(1)
                .expect("capture_test_clip_blocking(1)");
            assert!(!clip_id.is_empty());
            assert!(
                Path::new(&path_str).is_file(),
                "expected test clip at {path_str}"
            );

            std::thread::sleep(Duration::from_millis(350));
            let after_tel = rec.telemetry_snapshot();
            if after_tel.active_game.is_none() {
                assert_eq!(after_tel.state, RecorderState::Idle);
                assert_eq!(after_tel.width, 0);
                assert_eq!(after_tel.height, 0);
                assert!(after_tel.active_audio_tracks.is_empty());
                assert_eq!(after_tel.audio_peak_db, -96.0);
            }
        }

        rec.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn manual_record_blocked_in_game_only_standby_and_finalize_cleans_up() {
        assert!(!can_start_manual_recording(false, false));
        assert!(can_start_manual_recording(true, false));
        assert!(can_start_manual_recording(false, true));
        assert!(can_start_manual_recording(true, true));

        let root = std::env::temp_dir().join(format!("lumaclip_w5_manual_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let clips = root.join("Clips");
        std::fs::create_dir_all(&clips).unwrap();
        let paths = LumaClipPaths {
            config_dir: root.clone(),
            data_dir: root.clone(),
            cache_dir: root.clone(),
            default_clips_dir: clips.clone(),
            config_file: root.join("config.toml"),
            db_file: root.join("clips.db"),
            ring_file: root.join("ring.luma"),
            thumbnails_dir: root.join("thumbs"),
            previews_dir: root.join("previews"),
        };

        let mut cfg = AppConfig::default_with_clips_dir(clips);
        cfg.buffer.storage_mode = RingStorageMode::RamOnly;

        // Verify finalize_manual_recording resets flag, emits ManualRecordToggled(false),
        // and removes an empty spill file cleanly.
        let spill_path = root.join("manual_test.luma");
        let spill = GopSpillFile::create(&spill_path).unwrap();
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let ui_notifier = UiNotifier::new(Some(ui_tx));
        let mut gop_counter = 0u64;
        let (gop_tx, _gop_rx) = bounded::<GopChunk>(8);
        let dropped_gops = Arc::new(AtomicU64::new(0));
        let mut manual_recording = true;
        let mut manual_spill = Some(spill);
        let mut save_workers = Vec::new();
        finalize_manual_recording(
            None,
            &mut gop_counter,
            &gop_tx,
            &dropped_gops,
            &cfg,
            &paths,
            &mut manual_recording,
            &mut manual_spill,
            "Elden Ring".into(),
            "eldenring.exe".into(),
            &ui_notifier,
            &mut save_workers,
            true,
        );
        assert!(!manual_recording);
        assert!(manual_spill.is_none());
        assert!(!spill_path.exists());
        assert!(matches!(
            ui_rx.try_recv().unwrap(),
            DaemonUiEvent::ManualRecordToggled { recording: false }
        ));

        // Verify ToggleManualRecord while in Game-Only Standby emits PipelineError and stays Idle
        // (needs a running pipeline thread, i.e. an NVIDIA GPU).
        if GpuDeviceContext::create_nvidia().is_err() {
            eprintln!("skipping live standby check: no NVIDIA GPU in this session");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let rec = RecorderHandle::start(paths, cfg, Some(tx)).expect("start in standby");
        std::thread::sleep(Duration::from_millis(350));
        if rec.telemetry_snapshot().active_game.is_none() {
            rec.toggle_manual_record().unwrap();
            let ev = rx
                .recv_timeout(Duration::from_secs(2))
                .expect("expected PipelineError when toggling manual record in standby");
            match ev {
                DaemonUiEvent::PipelineError { message } => {
                    assert!(message.contains("No active game detected"));
                }
                other => panic!("unexpected event: {other:?}"),
            }
            std::thread::sleep(Duration::from_millis(200));
            let tel = rec.telemetry_snapshot();
            assert_eq!(tel.state, RecorderState::Idle);
            assert_eq!(tel.width, 0);
            assert_eq!(tel.height, 0);
            let has_manual_spill = std::fs::read_dir(&root)
                .unwrap()
                .filter_map(|e| e.ok())
                .any(|e| e.file_name().to_string_lossy().starts_with("manual_"));
            assert!(!has_manual_spill, "no spill file should be created in standby");
        }

        rec.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    fn temp_paths(tag: &str) -> (PathBuf, LumaClipPaths, AppConfig) {
        let root = std::env::temp_dir().join(format!("lumaclip_{tag}_{}", Uuid::new_v4()));
        let clips = root.join("Clips");
        std::fs::create_dir_all(&clips).unwrap();
        let paths = LumaClipPaths {
            config_dir: root.clone(),
            data_dir: root.clone(),
            cache_dir: root.clone(),
            default_clips_dir: clips.clone(),
            config_file: root.join("config.toml"),
            db_file: root.join("clips.db"),
            ring_file: root.join("ring.luma"),
            thumbnails_dir: root.join("thumbs"),
            previews_dir: root.join("previews"),
        };
        let cfg = AppConfig::default_with_clips_dir(clips);
        (root, paths, cfg)
    }

    /// Regression (live GPU test, skipped where desktop capture is unavailable): Save Replay
    /// only saw GOPs that had already been flushed, so the 0-3 s right before the hotkey - the
    /// moment the user is trying to keep - was missing. Saving 1.5 s after capture starts, before
    /// the first 3 s GOP boundary, used to fail with "buffer is still filling".
    #[test]
    fn save_replay_includes_the_in_progress_gop() {
        let (root, paths, mut cfg) = temp_paths("save_flush");
        cfg.buffer.storage_mode = RingStorageMode::RamOnly;
        cfg.buffer.replay_duration_secs = 30;
        cfg.video.allow_desktop_recording = true;

        let can_capture_desktop = GpuDeviceContext::create_nvidia()
            .and_then(|g| DxgiOutputCapturer::new(g, cfg.video.monitor_index, cfg.video.capture_cursor))
            .is_ok();
        if !can_capture_desktop {
            eprintln!("skipping: NVIDIA desktop capture is not available in this session");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }

        let db_file = paths.db_file.clone();
        let rec = RecorderHandle::start(paths, cfg, None).expect("start recorder");
        let deadline = Instant::now() + Duration::from_secs(15);
        while rec.telemetry_snapshot().state != RecorderState::Buffering {
            assert!(Instant::now() < deadline, "capture never started");
            thread::sleep(Duration::from_millis(25));
        }
        thread::sleep(Duration::from_millis(1500));

        let (clip_id, path_str) = rec
            .save_replay_blocking(Some(30))
            .expect("save must include the partial GOP instead of reporting an empty buffer");
        assert!(Path::new(&path_str).is_file());
        let clip = ClipCatalog::open(&db_file)
            .unwrap()
            .get_clip(&clip_id)
            .unwrap()
            .expect("clip in catalog");
        assert!(
            (700..3_000).contains(&clip.duration_ms),
            "expected ~1.5 s of footage from the in-progress GOP, got {} ms",
            clip.duration_ms
        );

        // Capture keeps running after the flush and a second save still works.
        thread::sleep(Duration::from_millis(700));
        assert!(rec.save_replay_blocking(Some(30)).is_ok());

        rec.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Live GPU test (skipped where desktop capture is unavailable): a screenshot of what is
    /// being captured lands in the Screenshots folder and the library, is refused while
    /// capture is paused, and leaves the recording running.
    #[test]
    fn a_screenshot_is_taken_from_the_live_capture() {
        let (root, paths, mut cfg) = temp_paths("live_shot");
        cfg.buffer.storage_mode = RingStorageMode::RamOnly;
        cfg.video.allow_desktop_recording = true;

        let can_capture_desktop = GpuDeviceContext::create_nvidia()
            .and_then(|g| DxgiOutputCapturer::new(g, cfg.video.monitor_index, cfg.video.capture_cursor))
            .is_ok();
        if !can_capture_desktop {
            eprintln!("skipping: NVIDIA desktop capture is not available in this session");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }

        // The pictures are of this machine's real screen (and so are their thumbnails and
        // the clip saved below): whatever happens in this test, they must not outlive it.
        // Declared before the recorder, so it runs after the recorder is gone.
        struct RemoveFolder(PathBuf);
        impl Drop for RemoveFolder {
            fn drop(&mut self) {
                // A thumbnail still in the making keeps the folder for a moment.
                let deadline = Instant::now() + Duration::from_secs(15);
                while self.0.exists() && Instant::now() < deadline {
                    if std::fs::remove_dir_all(&self.0).is_err() {
                        thread::sleep(Duration::from_millis(100));
                    }
                }
                if self.0.exists() && !thread::panicking() {
                    panic!("could not remove the test's captures in {}", self.0.display());
                }
            }
        }
        let _cleanup = RemoveFolder(root.clone());

        let db_file = paths.db_file.clone();
        let shots_dir = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).screenshots_dir;
        let rec = RecorderHandle::start(paths, cfg, None).expect("start recorder");
        let deadline = Instant::now() + Duration::from_secs(15);
        while rec.telemetry_snapshot().state != RecorderState::Buffering {
            assert!(Instant::now() < deadline, "capture never started");
            thread::sleep(Duration::from_millis(25));
        }
        thread::sleep(Duration::from_millis(300));

        let (id, path_str) = rec.take_screenshot_blocking().expect("screenshot");
        let png = Path::new(&path_str);
        assert_eq!(png.parent().unwrap(), shots_dir);
        let bytes = std::fs::read(png).expect("PNG on disk");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let shot = ClipCatalog::open(&db_file)
            .unwrap()
            .get_screenshot(&id)
            .unwrap()
            .expect("screenshot in the library");
        // The frame as captured: at least as large as the video made from it.
        let tel = rec.telemetry_snapshot();
        assert!(shot.width >= tel.width && shot.height >= tel.height, "{shot:?} vs {}x{}", tel.width, tel.height);
        assert!(shot.width >= 128 && shot.height >= 128);
        assert_eq!(shot.is_hdr, shot.hdr_original_path.is_some());
        if let Some(original) = &shot.hdr_original_path {
            assert!(original.is_file());
        }

        // Paused: nothing may be captured, so nothing is.
        rec.set_paused(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while rec.telemetry_snapshot().state != RecorderState::Paused {
            assert!(Instant::now() < deadline, "never paused");
            thread::sleep(Duration::from_millis(25));
        }
        let err = rec.take_screenshot_blocking().unwrap_err();
        assert!(format!("{err:#}").contains("paused"), "{err:#}");
        rec.set_paused(false).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while rec.telemetry_snapshot().state != RecorderState::Buffering {
            assert!(Instant::now() < deadline, "never resumed");
            thread::sleep(Duration::from_millis(25));
        }

        // A second one works, and the recording went on through both.
        let (id2, _) = rec.take_screenshot_blocking().expect("second screenshot");
        assert_ne!(id, id2);
        assert_eq!(ClipCatalog::open(&db_file).unwrap().list_screenshots().unwrap().len(), 2);
        thread::sleep(Duration::from_millis(1200));
        assert!(rec.save_replay_blocking(Some(30)).is_ok(), "recording still runs");

        rec.shutdown();
        drop(rec);
        drop(_cleanup);
        assert!(!root.exists() && !png.exists());
    }

    /// Regression: a pipeline thread that died on its own stayed registered, so re-enabling
    /// Instant Replay was a no-op and commands went into a closed channel.
    #[test]
    fn dead_pipeline_thread_is_reaped_and_live_one_is_left_alone() {
        let mut none: Option<PipelineRuntime> = None;
        assert!(!reap_dead_pipeline(&mut none));

        let (cmd_tx, _cmd_rx) = bounded(1);
        let worker = thread::spawn(|| {});
        while !worker.is_finished() {
            thread::sleep(Duration::from_millis(1));
        }
        let mut dead = Some(PipelineRuntime {
            cmd_tx,
            stop_flag: Arc::new(AtomicBool::new(false)),
            worker,
        });
        assert!(reap_dead_pipeline(&mut dead));
        assert!(dead.is_none());

        let (cmd_tx, _cmd_rx) = bounded(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(2));
            }
        });
        let mut live = Some(PipelineRuntime {
            cmd_tx,
            stop_flag: Arc::clone(&stop),
            worker,
        });
        assert!(!reap_dead_pipeline(&mut live));
        assert!(live.is_some());
        stop.store(true, Ordering::Relaxed);
        let _ = live.take().unwrap().worker.join();
    }

    #[test]
    fn mark_pipeline_dead_reports_an_unarmed_recorder() {
        let tel = RwLock::new(DaemonTelemetry {
            state: RecorderState::Buffering,
            replay_enabled: true,
            active_game: Some("Elden Ring".into()),
            width: 3840,
            height: 2160,
            buffered_secs: 42,
            ..Default::default()
        });
        mark_pipeline_dead(&tel);
        let t = tel.read();
        assert_eq!(t.state, RecorderState::Off);
        assert!(!t.replay_enabled);
        assert_eq!(t.active_game, None);
        assert_eq!((t.width, t.height, t.buffered_secs), (0, 0, 0));
    }

    /// Regression: the spill file is the only copy of a manual recording and used to be deleted
    /// before the mux result was even looked at.
    #[test]
    fn failed_manual_save_keeps_the_spill_file() {
        let (root, paths, cfg) = temp_paths("spill_keep");
        let spill_path = root.join("manual_failed.luma");
        std::fs::write(&spill_path, b"LGOP but definitely not a valid record").unwrap();

        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let handle = spawn_manual_save_job(
            spill_path.clone(),
            2,
            "Elden Ring".into(),
            "eldenring.exe".into(),
            cfg,
            paths,
            UiNotifier::new(Some(ui_tx)),
        )
        .expect("spawn save job");
        handle.join().unwrap();

        assert!(spill_path.exists(), "failed save must not delete the recording");
        // The save was announced, then called off, then explained.
        let save_id = match ui_rx.try_recv().unwrap() {
            DaemonUiEvent::SaveStarted { save_id, kind, game_name } => {
                assert_eq!(kind, SaveKind::Recording);
                assert_eq!(game_name, "Elden Ring");
                save_id
            }
            other => panic!("unexpected event: {other:?}"),
        };
        match ui_rx.try_recv().unwrap() {
            DaemonUiEvent::SaveEnded { save_id: ended, clip_id } => {
                assert_eq!(ended, save_id);
                assert_eq!(clip_id, None);
            }
            other => panic!("unexpected event: {other:?}"),
        }
        match ui_rx.try_recv().unwrap() {
            DaemonUiEvent::PipelineError { message } => {
                assert!(message.contains("footage was kept"), "{message}");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(ui_rx.try_recv().is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// One second of footage the muxer accepts (HEVC, one audio track).
    fn tiny_gop(id: u64) -> GopChunk {
        let start = id as i64 * 1_000_000;
        GopChunk {
            gop_id: id,
            start_pts_us: start,
            end_pts_us: start + 1_000_000,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: lumaclip_core::VideoCodec::Hevc10Bit,
            color_epoch: ColorSpaceEpoch::SdrRec709,
            hdr_stats: HdrLightStats::default(),
            // VPS, SPS, PPS.
            sequence_header: vec![
                0, 0, 0, 1, 0x40, 0x01, 0x0C, 0, 0, 0, 1, 0x42, 0x01, 0x01, 0, 0, 0, 1, 0x44, 0x01, 0xC1,
            ],
            video_packets: (0..60i64)
                .map(|f| StoredVideoPacket {
                    data: vec![0, 0, 0, 1, 0x02, 0x01, 0x55, f as u8 | 1],
                    pts_us: start + f * 16_667,
                    duration_us: 16_667,
                    is_keyframe: f == 0,
                })
                .collect(),
            audio_packets: (0..46i64)
                .map(|a| StoredAudioPacket {
                    track_index: 0,
                    track_name: "Game".into(),
                    data: vec![0x21, 0x10, a as u8],
                    pts_us: start + a * 21_333,
                    duration_us: 21_333,
                })
                .collect(),
            markers: Vec::new(),
        }
    }

    /// The events a save sent, without the thumbnail's (it comes whenever FFmpeg is done,
    /// or not at all where there is no FFmpeg).
    fn save_events(rx: &std::sync::mpsc::Receiver<DaemonUiEvent>) -> Vec<DaemonUiEvent> {
        rx.try_iter()
            .filter(|ev| !matches!(ev, DaemonUiEvent::ThumbnailReady { .. }))
            .collect()
    }

    #[test]
    fn a_save_ticket_says_started_and_ended_once_each_whatever_happens() {
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let ui = UiNotifier::new(Some(ui_tx));
        // Any copy of the notifier knows about the save: the recorder thread makes the
        // ticket, and the telemetry is read through another copy.
        let other_copy = ui.clone();

        // A save that works.
        let ticket = ui.begin_save(SaveKind::Replay, "Elden Ring");
        let id = match ui_rx.try_recv().unwrap() {
            DaemonUiEvent::SaveStarted { save_id, kind, game_name } => {
                assert_eq!((kind, game_name.as_str()), (SaveKind::Replay, "Elden Ring"));
                save_id
            }
            other => panic!("unexpected event: {other:?}"),
        };
        assert!(ui_rx.try_recv().is_err(), "nothing more until the save is over");
        assert_eq!(
            other_copy.saves_in_progress(),
            vec![SaveInProgress {
                save_id: id.clone(),
                kind: SaveKind::Replay,
                game_name: "Elden Ring".into(),
            }]
        );
        ticket.saved("clip-1");
        match ui_rx.try_recv().unwrap() {
            DaemonUiEvent::SaveEnded { save_id, clip_id } => {
                assert_eq!(save_id, id);
                assert_eq!(clip_id.as_deref(), Some("clip-1"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(other_copy.saves_in_progress().is_empty());
        assert!(ui_rx.try_recv().is_err(), "ended once");

        // Two at once, the first one failing (its ticket is simply let go).
        let first = ui.begin_save(SaveKind::Recording, "A");
        let second = ui.begin_save(SaveKind::Replay, "B");
        let ids: Vec<String> = ui.saves_in_progress().into_iter().map(|s| s.save_id).collect();
        assert_eq!(ids.len(), 2);
        drop(first);
        assert_eq!(
            ui.saves_in_progress().into_iter().map(|s| s.game_name).collect::<Vec<_>>(),
            vec!["B".to_string()]
        );
        let ended: Vec<_> = ui_rx
            .try_iter()
            .filter_map(|ev| match ev {
                DaemonUiEvent::SaveEnded { save_id, clip_id } => Some((save_id, clip_id)),
                _ => None,
            })
            .collect();
        assert_eq!(ended, vec![(ids[0].clone(), None)]);

        // A crash while a save is under way still takes the sign down.
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _held = second;
            panic!("the save crashed");
        }));
        assert!(crashed.is_err());
        match ui_rx.try_recv().unwrap() {
            DaemonUiEvent::SaveEnded { save_id, clip_id } => {
                assert_eq!(save_id, ids[1]);
                assert_eq!(clip_id, None);
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(ui.saves_in_progress().is_empty());

        // A notifier nobody listens to (the recorder run without a window) works the same.
        let silent = UiNotifier::default();
        let ticket = silent.begin_save(SaveKind::Replay, "C");
        assert_eq!(silent.saves_in_progress().len(), 1);
        drop(ticket);
        assert!(silent.saves_in_progress().is_empty());
    }

    /// The order of what a save job says, for a replay kept in memory and for one read
    /// back from the buffer file. "Before the library is tidied" is shown for a save by
    /// hotkey, where the clip and the tidy are announced on one channel. For a save by
    /// button the answer travels on a channel of its own, so the test sees that it came
    /// and what was said, not which came first. (That the save is announced the moment
    /// it is accepted is the Save Replay handler's doing, which makes the ticket before
    /// anything else; no test reaches into the recorder loop for that.)
    #[test]
    fn a_replay_save_reports_the_clip_before_the_library_is_tidied() {
        for (tag, mode) in [
            ("save_order_ram", RingStorageMode::RamOnly),
            ("save_order_disk", RingStorageMode::DiskCircular),
        ] {
            a_replay_save_in_order(tag, mode);
        }
    }

    /// Removes a test's folder when the test is over, also when an assertion in it failed
    /// (a buffer file on disk is 64 MB). Made first in a test, so that it goes last.
    struct RemoveFolder(PathBuf);

    impl Drop for RemoveFolder {
        fn drop(&mut self) {
            // A thumbnail still in the making keeps the folder for a moment, and can put
            // its own folder back after a removal that came too early: look again.
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                let _ = std::fs::remove_dir_all(&self.0);
                thread::sleep(Duration::from_millis(250));
                if !self.0.exists() {
                    break;
                }
            }
        }
    }

    fn a_replay_save_in_order(tag: &str, mode: RingStorageMode) {
        let (root, paths, mut cfg) = temp_paths(tag);
        let _cleanup = RemoveFolder(root);
        cfg.buffer.storage_mode = mode;
        // Small figures: a buffer file is never smaller than its minimum of 64 MB.
        let (mut ring, snapshotter) = open_split(mode, &paths.ring_file, 10, 2_000).unwrap();
        for id in 0..3 {
            ring.push_gop(tiny_gop(id)).unwrap();
        }
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let ui = UiNotifier::new(Some(ui_tx));
        // By hotkey (`reply` is None: the clip is announced), or by button (the clip goes
        // to whoever waits for the answer).
        let save_with = |ui: &UiNotifier, reply: Option<Sender<Result<(String, PathBuf)>>>| {
            let ticket = ui.begin_save(SaveKind::Replay, "Elden Ring");
            spawn_replay_save_job(
                snapshotter.clone(),
                None,
                30,
                "Elden Ring".into(),
                "eldenring.exe".into(),
                cfg.clone(),
                paths.clone(),
                reply.is_none(),
                ui.clone(),
                reply,
                ticket,
            )
            .expect("spawn save job")
            .join()
            .unwrap();
        };
        let save = |ui: &UiNotifier| save_with(ui, None);

        // A save with nothing to tidy: started, ended with the clip's id, then the clip.
        save(&ui);
        let events = save_events(&ui_rx);
        let (save_id, first_clip) = match events.as_slice() {
            [DaemonUiEvent::SaveStarted { save_id, kind: SaveKind::Replay, .. }, DaemonUiEvent::SaveEnded { save_id: ended, clip_id: Some(made) }, DaemonUiEvent::ReplaySaved { clip_id, .. }] =>
            {
                assert_eq!(ended, save_id);
                assert_eq!(made, clip_id);
                (save_id.clone(), clip_id.clone())
            }
            other => panic!("unexpected events: {other:?}"),
        };
        assert_ne!(save_id, first_clip, "a save and its clip have ids of their own");
        assert!(ui.saves_in_progress().is_empty());
        let catalog = ClipCatalog::open(&paths.db_file).unwrap();
        let saved = catalog.get_clip(&first_clip).unwrap().expect("clip in the library");
        assert!(saved.file_path.is_file());

        // An entry whose file is gone. The next save drops it, and says so only after the
        // new clip has been reported: nobody waits for that check to see their clip.
        let mut gone = saved.clone();
        gone.id = "gone".into();
        gone.file_path = saved.file_path.with_file_name("deleted-by-hand.mp4");
        catalog.insert_clip(&gone).unwrap();
        save(&ui);
        let events = save_events(&ui_rx);
        let second_clip = match events.as_slice() {
            [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: Some(_), .. }, DaemonUiEvent::ReplaySaved { clip_id, .. }, DaemonUiEvent::LibraryChanged { removed: 1 }] => {
                clip_id.clone()
            }
            other => panic!("unexpected events: {other:?}"),
        };
        assert!(catalog.get_clip("gone").unwrap().is_none());
        assert!(catalog.get_clip(&first_clip).unwrap().is_some());
        assert!(catalog.get_clip(&second_clip).unwrap().is_some());

        // By button, again with an entry to drop: the clip comes as the answer and is not
        // announced a second time, and the Library is still told that entries went.
        catalog.insert_clip(&gone).unwrap();
        let (reply_tx, reply_rx) = bounded(1);
        save_with(&ui, Some(reply_tx));
        let (third_clip, third_path) = reply_rx.try_recv().unwrap().expect("the save worked");
        assert!(third_path.is_file());
        match save_events(&ui_rx).as_slice() {
            [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: Some(made), .. }, DaemonUiEvent::LibraryChanged { removed: 1 }] => {
                assert_eq!(made, &third_clip);
            }
            other => panic!("unexpected events: {other:?}"),
        }
        assert!(catalog.get_clip("gone").unwrap().is_none());
        assert!(ui.saves_in_progress().is_empty());
    }

    /// A manual recording that saves: the recording's own file is let go once the clip is
    /// in the library, the sign comes down naming the clip, and the clip is announced.
    #[test]
    fn a_manual_recording_that_saves_names_its_clip_and_lets_the_spill_go() {
        let (root, paths, cfg) = temp_paths("manual_saved");
        let _cleanup = RemoveFolder(root.clone());
        let spill_path = root.join("manual_ok.luma");
        let mut spill = GopSpillFile::create(&spill_path).unwrap();
        for id in 0..3 {
            spill.push_gop(&tiny_gop(id)).unwrap();
        }
        spill.flush().unwrap();
        drop(spill);

        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let ui = UiNotifier::new(Some(ui_tx));
        spawn_manual_save_job(
            spill_path.clone(),
            3,
            "Elden Ring".into(),
            "eldenring.exe".into(),
            cfg,
            paths.clone(),
            ui.clone(),
        )
        .expect("spawn save job")
        .join()
        .unwrap();

        let clip = match save_events(&ui_rx).as_slice() {
            [DaemonUiEvent::SaveStarted { save_id, kind: SaveKind::Recording, .. }, DaemonUiEvent::SaveEnded { save_id: ended, clip_id: Some(made) }, DaemonUiEvent::ReplaySaved { clip_id, duration_ms, .. }] =>
            {
                assert_eq!(ended, save_id);
                assert_eq!(made, clip_id);
                assert!(*duration_ms >= 2_900, "three seconds were recorded: {duration_ms}");
                clip_id.clone()
            }
            other => panic!("unexpected events: {other:?}"),
        };
        assert!(ui.saves_in_progress().is_empty());
        assert!(!spill_path.exists(), "the footage is in the clip now");
        let catalog = ClipCatalog::open(&paths.db_file).unwrap();
        assert!(catalog.get_clip(&clip).unwrap().expect("clip in the library").file_path.is_file());
    }

    #[test]
    fn a_replay_save_that_fails_takes_its_sign_down_and_says_why() {
        let (root, paths, mut cfg) = temp_paths("save_ticket_fail");
        cfg.buffer.storage_mode = RingStorageMode::RamOnly;
        // Nothing buffered yet.
        let (_ring, snapshotter) =
            open_split(RingStorageMode::RamOnly, &paths.ring_file, 30, 20_000).unwrap();
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let ui = UiNotifier::new(Some(ui_tx));

        // By hotkey: the reason comes as a notice.
        let ticket = ui.begin_save(SaveKind::Replay, "Elden Ring");
        spawn_replay_save_job(
            snapshotter.clone(),
            None,
            30,
            "Elden Ring".into(),
            "eldenring.exe".into(),
            cfg.clone(),
            paths.clone(),
            true,
            ui.clone(),
            None,
            ticket,
        )
        .expect("spawn save job")
        .join()
        .unwrap();
        match save_events(&ui_rx).as_slice() {
            [DaemonUiEvent::SaveStarted { save_id, .. }, DaemonUiEvent::SaveEnded { save_id: ended, clip_id: None }, DaemonUiEvent::PipelineError { message }] =>
            {
                assert_eq!(ended, save_id);
                assert!(message.starts_with("Save replay failed:"), "{message}");
            }
            other => panic!("unexpected events: {other:?}"),
        }
        assert!(ui.saves_in_progress().is_empty());

        // By button: the reason goes to whoever is waiting for the answer, not out as a
        // notice, and the sign still comes down.
        let (reply_tx, reply_rx) = bounded(1);
        let ticket = ui.begin_save(SaveKind::Replay, "Elden Ring");
        spawn_replay_save_job(
            snapshotter,
            None,
            30,
            "Elden Ring".into(),
            "eldenring.exe".into(),
            cfg,
            paths,
            false,
            ui.clone(),
            Some(reply_tx),
            ticket,
        )
        .expect("spawn save job")
        .join()
        .unwrap();
        assert!(reply_rx.try_recv().unwrap().is_err());
        assert!(matches!(
            save_events(&ui_rx).as_slice(),
            [DaemonUiEvent::SaveStarted { .. }, DaemonUiEvent::SaveEnded { clip_id: None, .. }]
        ));
        assert!(ui.saves_in_progress().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_ring_removal_never_deletes_the_active_ring_under_another_spelling() {
        let dir = std::env::temp_dir().join(format!("lumaclip_ringrm_{}", Uuid::new_v4()));
        let other = dir.join("Other");
        std::fs::create_dir_all(&other).unwrap();
        let ring = dir.join("ring.luma");
        std::fs::write(&ring, b"live").unwrap();

        // Same file, different spelling: must survive.
        let respelled = dir.join("Other").join("..").join("RING.LUMA");
        assert!(remove_stale_ring_file(&respelled, Some(&ring)));
        assert!(ring.exists(), "the active ring was deleted");

        // A genuinely different file is removed; a missing one is a no-op.
        let old = other.join("ring.luma");
        std::fs::write(&old, b"old").unwrap();
        assert!(remove_stale_ring_file(&old, Some(&ring)));
        assert!(!old.exists() && ring.exists());
        assert!(remove_stale_ring_file(&old, Some(&ring)));
        // RAM mode (no active disk ring): the old file goes.
        assert!(remove_stale_ring_file(&ring, None));
        assert!(!ring.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encoder_retries_back_off_after_repeated_failures() {
        let ms = |n| encoder_retry_delay(n).as_millis();
        assert_eq!((ms(1), ms(2)), (0, 0), "the first failures retry immediately");
        assert_eq!((ms(3), ms(4), ms(5), ms(8), ms(500)), (250, 500, 1000, 5000, 5000));

        // The user is told exactly once, not on every failed frame.
        let (tx, rx) = std::sync::mpsc::channel();
        let ui = UiNotifier::new(Some(tx));
        let mut failures = 0u32;
        let mut retry_at = Instant::now();
        for _ in 0..20 {
            note_encoder_failure(&mut failures, &mut retry_at, &ui, "boom");
        }
        let notices = rx
            .try_iter()
            .filter(|e| matches!(e, DaemonUiEvent::PipelineError { .. }))
            .count();
        assert_eq!(notices, 1);
        assert!(retry_at > Instant::now());
    }

    #[test]
    fn manual_spill_goes_to_the_temporary_buffer_folder_when_one_is_set() {
        let (root, paths, mut cfg) = temp_paths("spill_dir");
        assert_eq!(manual_spill_dir(&cfg, &paths), paths.cache_dir);

        let buffer_dir = root.join("buffer-drive");
        std::fs::create_dir_all(&buffer_dir).unwrap();
        cfg.buffer.ring_dir = Some(buffer_dir.clone());
        assert_eq!(manual_spill_dir(&cfg, &paths), buffer_dir);

        // A configured folder that does not exist (drive unplugged) falls back to the cache.
        cfg.buffer.ring_dir = Some(root.join("missing-drive"));
        assert_eq!(manual_spill_dir(&cfg, &paths), paths.cache_dir);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_spill_can_only_be_claimed_by_one_save_worker_at_a_time() {
        let path = std::env::temp_dir().join(format!("manual_claim_{}.luma", Uuid::new_v4()));
        let first = SpillSaveClaim::try_claim(&path).expect("first claim");
        assert!(SpillSaveClaim::try_claim(&path).is_none(), "already being saved");
        drop(first);
        assert!(SpillSaveClaim::try_claim(&path).is_some(), "released when the worker ends");
    }

    #[test]
    fn orphaned_spill_scan_and_recovery_only_touch_stale_manual_spills() {
        let (root, paths, cfg) = temp_paths("spill_orphans");
        let unreadable = root.join("manual_aaaa.luma");
        std::fs::write(&unreadable, b"garbage").unwrap();
        std::fs::write(root.join("ring.luma"), b"ring").unwrap();
        std::fs::write(root.join("manual_notes.txt"), b"x").unwrap();

        // A file that may still be written by a live recording is never considered orphaned.
        assert!(find_orphaned_manual_spills(&root, Duration::from_secs(3600)).is_empty());
        assert_eq!(
            find_orphaned_manual_spills(&root, Duration::ZERO),
            vec![unreadable.clone()]
        );
        assert!(find_orphaned_manual_spills(&root.join("missing"), Duration::ZERO).is_empty());

        // Nothing salvageable -> the dead file is cleaned up, unrelated files are untouched.
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        recover_orphaned_manual_spills(cfg, paths, UiNotifier::new(Some(ui_tx)), Duration::ZERO)
            .expect("recovery worker")
            .join()
            .unwrap();
        assert!(!unreadable.exists());
        assert!(root.join("ring.luma").exists());
        assert!(root.join("manual_notes.txt").exists());
        assert!(ui_rx.try_recv().is_err(), "no clip event for an unreadable spill");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn select_effective_codec_falls_back_to_hevc_on_rtx_20_30_and_errors_without_nvenc() {
        use lumaclip_core::VideoCodec;

        assert_eq!(
            select_effective_codec(VideoCodec::Av110Bit, true, true).unwrap(),
            VideoCodec::Av110Bit
        );
        // RTX 20/30: no AV1 10-bit -> seamless HEVC 10-bit fallback
        assert_eq!(
            select_effective_codec(VideoCodec::Av110Bit, false, true).unwrap(),
            VideoCodec::Hevc10Bit
        );
        assert_eq!(
            select_effective_codec(VideoCodec::Hevc10Bit, false, true).unwrap(),
            VideoCodec::Hevc10Bit
        );
        assert!(select_effective_codec(VideoCodec::Av110Bit, false, false).is_err());
    }

    #[test]
    fn build_unique_clip_dest_saves_flat_under_lumaclip_clips_with_clean_stem() {
        let root = std::env::temp_dir().join(format!("lumaclip_flat_dest_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let cfg = AppConfig::default_with_clips_dir(root.clone());

        let (_, path) = build_unique_clip_dest(
            "12345678-aaaa-bbbb-cccc-000000000000",
            "Americas | larp 29 fps 34.8 ms/frame 6591 draws/frame",
            &cfg,
        )
        .unwrap();

        let expected_clips_dir = root.join("LumaClip").join("Clips");
        assert_eq!(path.parent().unwrap(), expected_clips_dir.as_path());
        let fname = path.file_name().unwrap().to_string_lossy();
        assert!(fname.starts_with("Americas_larp_29_fps_34_8_ms_frame_6591_"));
        assert!(fname.ends_with("_12345678.mp4"));

        // Stem collapses repeated punctuation, trims edges, and stays bounded
        assert_eq!(sanitize_clip_stem("   "), "Desktop");
        assert_eq!(sanitize_clip_stem("Path of Exile 2!!"), "Path_of_Exile_2");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Every recording quality step, at every picture size, frame rate and codec this GPU
    /// can encode, has to be a bitrate NVENC accepts: a step it refused would stop the
    /// recording the moment it was chosen. Opens encoder sessions on the real GPU (skipped
    /// without an NVIDIA one); no frame is encoded and nothing is written, so this says
    /// that a session opens, not which level and tier NVENC writes into the stream.
    ///
    /// Balanced, whose bitrates are the ones LumaClip has always used, is tried first for
    /// each size, frame rate and codec. When that does not open, the reason is not the
    /// bitrate (a size this GPU cannot encode, every encoder session in use by another
    /// program) and the combination is left out.
    #[test]
    fn every_quality_step_opens_an_encoder_session_on_this_gpu() {
        use lumaclip_core::{EncoderMode, QualityTier, VideoCodec, VideoConfig};

        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipping: no NVIDIA GPU in this session");
            return;
        };
        let Ok(caps) = NvencEncoder::probe_capabilities(&gpu.device) else {
            eprintln!("skipping: NVENC is not available in this session");
            return;
        };
        let codecs: Vec<VideoCodec> = [
            (VideoCodec::Av110Bit, caps.supports_av1_10bit),
            (VideoCodec::Hevc10Bit, caps.supports_hevc_10bit),
        ]
        .into_iter()
        .filter_map(|(codec, supported)| supported.then_some(codec))
        .collect();
        if codecs.is_empty() {
            eprintln!("skipping: this GPU encodes neither 10-bit AV1 nor 10-bit HEVC");
            return;
        }

        let mut sessions = 0;
        for (w, h) in [(1920u32, 1080u32), (2560, 1440), (3840, 2160)] {
            let pool = match ColorConvertPipeline::new(gpu.clone(), w, h, true) {
                Ok(pool) => pool,
                Err(e) => {
                    eprintln!("skipping {w}x{h}: no frame pool ({e:#})");
                    continue;
                }
            };
            for &codec in &codecs {
                for fps in [60u32, 120] {
                    let open = |quality_tier: QualityTier, encoder_mode: EncoderMode| {
                        let video = VideoConfig {
                            fps,
                            codec,
                            quality_tier,
                            encoder_mode,
                            // The most a custom setting can ask for.
                            custom_cq: 12,
                            custom_max_bitrate_mbps: 200,
                            ..VideoConfig::default()
                        };
                        let mut rate_control = video.resolve_encode_params(w, h);
                        rate_control.split_frame_encoding &= caps.supports_split_frame;
                        let mbps = rate_control.max_bitrate_kbps / 1000;
                        NvencEncoder::new(
                            &gpu.device,
                            &pool.pool_textures(),
                            NvencSessionConfig {
                                width: w,
                                height: h,
                                fps,
                                codec,
                                input_format: pool.output_format(),
                                color_epoch: ColorSpaceEpoch::SdrRec709,
                                rate_control,
                            },
                        )
                        // The session is closed again here, before the next one opens.
                        .map(drop)
                        .map_err(|e| (mbps, e))
                    };

                    // Balanced in Quality mode is what every version up to 1.1.0 asked for.
                    if let Err((_, e)) = open(QualityTier::Balanced, EncoderMode::Quality) {
                        eprintln!("skipping {codec:?} {w}x{h}@{fps}: no session even at Balanced ({e:#})");
                        continue;
                    }
                    sessions += 1;
                    for encoder_mode in [EncoderMode::Quality, EncoderMode::Performance] {
                        for quality_tier in [
                            QualityTier::Compact,
                            QualityTier::Balanced,
                            QualityTier::Archival,
                            QualityTier::Maximum,
                            QualityTier::Custom,
                        ] {
                            if let Err((mbps, e)) = open(quality_tier, encoder_mode) {
                                // Balanced opened a moment ago with everything else the same.
                                panic!(
                                    "NVENC refused {codec:?} {w}x{h}@{fps} {quality_tier:?} in {encoder_mode:?} mode (up to {mbps} Mbps): {e:#}"
                                );
                            }
                            sessions += 1;
                        }
                    }
                }
            }
        }
        if sessions == 0 {
            eprintln!("skipping: no encoder session could be opened at all in this session");
        }
    }

    #[test]
    fn a_frame_is_encoded_again_only_when_it_is_the_one_converted_last() {
        // The game showed nothing new since the last conversion: slot 1 goes in again.
        assert_eq!(slot_to_encode_again(false, Some(41), 41, Some(1)), Some(1));
        // A new picture.
        assert_eq!(slot_to_encode_again(false, Some(41), 42, Some(1)), None);
        // The first frame of a GOP is always converted, whatever was converted before:
        // every rebuild of the encoder starts a GOP, and every GOP gets a histogram sample.
        assert_eq!(slot_to_encode_again(true, Some(41), 41, Some(1)), None);
        // Nothing converted yet, or the pool was rebuilt since.
        assert_eq!(slot_to_encode_again(false, None, 41, Some(1)), None);
        assert_eq!(slot_to_encode_again(false, Some(41), 41, None), None);
        // A capturer that has handed out nothing reports 0; that is no picture either.
        assert_eq!(slot_to_encode_again(false, None, 0, None), None);
    }

    /// A full-size picture of smooth shading and hard edges; `seed` moves the edges, so
    /// two seeds are two frames with motion between them.
    fn test_picture(
        gpu: &GpuDeviceContext,
        width: u32,
        height: u32,
        seed: u32,
    ) -> windows::Win32::Graphics::Direct3D11::ID3D11Texture2D {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };

        let mut pixels = vec![0u8; (width * height * 4) as usize];
        for (i, px) in pixels.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i as u32 % width, i as u32 / width);
            let tile = ((x + seed * 24) / 96 + y / 96) % 2;
            px[0] = (40 + tile * 120) as u8;
            px[1] = (y * 200 / height.max(1) + 20) as u8;
            px[2] = (x * 200 / width.max(1) + 20) as u8;
            px[3] = 255;
        }
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr() as *const _,
                SysMemPitch: width * 4,
                SysMemSlicePitch: 0,
            };
            let mut tex = None;
            gpu.device
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
                .expect("CreateTexture2D");
            tex.expect("texture null")
        }
    }

    /// Both encoder modes, on the real GPU, fed the way the recorder feeds them since it
    /// stopped converting a picture twice: a new picture, then the same pool slot again.
    /// Every frame, new or repeated, has to come back as a packet with its own time.
    /// Prints, for each size, codec and frame rate, what a frame took to encode and the
    /// video memory the open session added, per mode: the numbers the Performance mode is
    /// there to bring down. (The sizes are printed and not checked: this picture moves so
    /// much that the encoder sits at its bitrate limit, and then spends the limit on a
    /// repeated frame too, improving it. That is the encoder's doing and was the same
    /// when the repeated picture was converted a second time.) Skipped without an NVIDIA
    /// GPU; a combination that does not open in Quality mode (what every version up to
    /// 1.1.0 asked for) is left out, one that then does not open in Performance mode fails.
    #[test]
    fn both_encoder_modes_encode_new_and_repeated_frames_on_this_gpu() {
        use lumaclip_core::{EncoderMode, VideoCodec, VideoConfig};

        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipping: no NVIDIA GPU in this session");
            return;
        };
        let Ok(caps) = NvencEncoder::probe_capabilities(&gpu.device) else {
            eprintln!("skipping: NVENC is not available in this session");
            return;
        };
        let codecs: Vec<VideoCodec> = [
            (VideoCodec::Av110Bit, caps.supports_av1_10bit),
            (VideoCodec::Hevc10Bit, caps.supports_hevc_10bit),
        ]
        .into_iter()
        .filter_map(|(codec, supported)| supported.then_some(codec))
        .collect();

        const FRAMES: usize = 40;
        let mean = |values: &[f32]| values.iter().sum::<f32>() / values.len().max(1) as f32;

        for (w, h) in [(1920u32, 1080u32), (2560, 1440), (3840, 2160)] {
            let mut pool = match ColorConvertPipeline::new(gpu.clone(), w, h, true) {
                Ok(pool) => pool,
                Err(e) => {
                    eprintln!("skipping {w}x{h}: no frame pool ({e:#})");
                    continue;
                }
            };
            let pictures = [test_picture(&gpu, w, h, 1), test_picture(&gpu, w, h, 2)];
            // What this process holds with no encoder session open, once the pictures
            // and both pool slots have been used: what a session's memory is counted from.
            for picture in &pictures {
                pool.convert(picture, false, false).expect("convert");
            }
            unsafe { gpu.context.Flush() };
            std::thread::sleep(Duration::from_millis(100));
            let without_session_mb = gpu.process_video_memory_mb();
            for &codec in &codecs {
                for fps in [60u32, 120] {
                    for encoder_mode in [EncoderMode::Quality, EncoderMode::Performance] {
                        let video = VideoConfig {
                            fps,
                            codec,
                            encoder_mode,
                            ..VideoConfig::default()
                        };
                        let mut rate_control = video.resolve_encode_params(w, h);
                        rate_control.split_frame_encoding &= caps.supports_split_frame;
                        let split = rate_control.split_frame_encoding;

                        let mut enc = match NvencEncoder::new(
                            &gpu.device,
                            &pool.pool_textures(),
                            NvencSessionConfig {
                                width: w,
                                height: h,
                                fps,
                                codec,
                                input_format: pool.output_format(),
                                color_epoch: ColorSpaceEpoch::SdrRec709,
                                rate_control,
                            },
                        ) {
                            Ok(enc) => enc,
                            Err(e) if encoder_mode == EncoderMode::Quality => {
                                eprintln!("skipping {codec:?} {w}x{h}@{fps}: no session ({e:#})");
                                break;
                            }
                            Err(e) => panic!(
                                "NVENC opened {codec:?} {w}x{h}@{fps} in Quality mode and refused it in Performance mode: {e:#}"
                            ),
                        };

                        let (mut new_ms, mut new_bytes) = (Vec::new(), Vec::new());
                        let (mut again_ms, mut again_bytes) = (Vec::new(), Vec::new());
                        for i in 0..FRAMES {
                            // Even ticks bring a new picture, odd ticks none: a game at
                            // half the recording's frame rate.
                            let repeated = i % 2 == 1;
                            let slot = if repeated {
                                pool.last_converted_slot().expect("converted on the tick before")
                            } else {
                                pool.convert(&pictures[(i / 2) % 2], false, false)
                                    .expect("convert")
                                    .slot_index
                            };
                            let pts_us = i as i64 * 1_000_000 / i64::from(fps);
                            let pkt = enc
                                .encode_pool_slot(slot, pts_us, i == 0)
                                .unwrap_or_else(|e| {
                                    panic!("{codec:?} {w}x{h}@{fps} {encoder_mode:?}: frame {i} was not encoded: {e:#}")
                                });
                            assert!(
                                !pkt.data.is_empty(),
                                "{codec:?} {w}x{h}@{fps} {encoder_mode:?}: frame {i} came back empty"
                            );
                            assert_eq!(pkt.pts_us, pts_us);
                            assert_eq!(pkt.is_keyframe, i == 0, "frame {i}");
                            // The first frames warm the session up.
                            if i >= 4 {
                                let (ms, bytes) = if repeated {
                                    (&mut again_ms, &mut again_bytes)
                                } else {
                                    (&mut new_ms, &mut new_bytes)
                                };
                                ms.push(pkt.encode_time_ms);
                                bytes.push(pkt.data.len() as f32);
                            }
                        }
                        let session_mb = match (without_session_mb, gpu.process_video_memory_mb()) {
                            (Some(without), Some(now)) => format!("{:.0} MB", now - without),
                            _ => "unknown".to_string(),
                        };
                        eprintln!(
                            "{codec:?} {w}x{h}@{fps} {encoder_mode:?}{}: session video memory {session_mb}; new frame (convert + encode) {:.2} ms / {:.0} KB, repeated frame (encode only) {:.2} ms / {:.1} KB",
                            if split { " (split across encoders)" } else { "" },
                            mean(&new_ms),
                            mean(&new_bytes) / 1024.0,
                            mean(&again_ms),
                            mean(&again_bytes) / 1024.0,
                        );
                        // Let the closed session's memory go before the next one is measured.
                        drop(enc);
                        unsafe { gpu.context.Flush() };
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
    }

    #[test]
    fn saving_to_a_drive_that_is_not_connected_says_so_in_plain_words() {
        // A drive letter nothing is mounted on stands in for a memory card that was taken out.
        let Some(letter) = ('D'..='Z')
            .rev()
            .find(|l| !matches!(Path::new(&format!("{l}:\\")).try_exists(), Ok(true)))
        else {
            eprintln!("skipping: every drive letter is in use");
            return;
        };
        let cfg = AppConfig::default_with_clips_dir(PathBuf::from(format!("{letter}:\\Games")));
        let err = build_unique_clip_dest("12345678-aaaa-bbbb-cccc-000000000000", "Game", &cfg)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.starts_with(&format!("{letter}:\\ is not connected")) && msg.ends_with("in Settings"),
            "{msg}"
        );
        let err = ensure_output_folder(
            &PathBuf::from(format!("{letter}:\\Games\\LumaClip\\Screenshots")),
            "screenshots",
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("where your screenshots are saved"), "{err:#}");

        // A drive that is there: the folder is made, nested or not, and making it twice is fine.
        let root = std::env::temp_dir().join(format!("lumaclip_out_dir_{}", Uuid::new_v4()));
        let nested = root.join("a").join("b");
        ensure_output_folder(&nested, "clips").unwrap();
        ensure_output_folder(&nested, "clips").unwrap();
        assert!(nested.is_dir());
        // Something in the way that is not a missing drive keeps the real reason.
        let blocker = root.join("file.txt");
        std::fs::write(&blocker, b"x").unwrap();
        let err = ensure_output_folder(&blocker.join("sub"), "clips").unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("could not create the clips folder") && !msg.contains("not connected"), "{msg}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
