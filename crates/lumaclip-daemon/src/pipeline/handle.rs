//! The recorder as the rest of the program sees it: start, stop, commands, status.

use super::*;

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

pub(super) struct PipelineRuntime {
    pub(super) cmd_tx: Sender<PipelineCommand>,
    pub(super) stop_flag: Arc<AtomicBool>,
    pub(super) worker: JoinHandle<()>,
}

pub struct RecorderHandle {
    pub(super) paths: LumaClipPaths,
    pub telemetry: Arc<RwLock<DaemonTelemetry>>,
    pub config: Arc<RwLock<AppConfig>>,
    pub(super) ui_notifier: UiNotifier,
    pub(super) runtime: Mutex<Option<PipelineRuntime>>,
    pub(super) lifecycle_lock: Mutex<()>,
    pub(super) hotkey_suspend_gen: Arc<AtomicU64>,
    /// Written by the recorder's threads, read by [`Self::telemetry_snapshot`].
    pub(super) vitals: Arc<Vitals>,
    /// Clips that must not be removed now: see [`ClipsInUse`].
    pub clips_in_use: ClipsInUse,
    pub thumbnails: ThumbnailQueue,
}

/// What the panel behind the light shows about the recorder itself. Counted since the
/// recorder began with the game (or the screen) it records now.
#[derive(Debug, Clone, Default)]
pub struct RecorderDetails {
    /// "The game's own window, 3840 x 2160, 60 fps, HDR"
    pub picture: String,
    pub lanes: Vec<LaneStatus>,
    pub frames: u64,
    pub late_frames: u64,
    pub written_bytes: u64,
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

        let telemetry = Arc::new(RwLock::new(initial_tel));
        let config = Arc::new(RwLock::new(config));
        let ui_notifier = start_save_services(ui_tx, &paths, &config, &telemetry);
        let handle = Self {
            paths,
            telemetry,
            config,
            clips_in_use: ui_notifier.clips_in_use.clone(),
            thumbnails: ui_notifier.thumbnails.clone(),
            ui_notifier,
            runtime: Mutex::new(None),
            lifecycle_lock: Mutex::new(()),
            hotkey_suspend_gen: Arc::new(AtomicU64::new(0)),
            vitals: Arc::default(),
        };

        if initial_enabled {
            let _guard = handle.lifecycle_lock.lock();
            handle.spawn_pipeline_locked()?;
        }

        Ok(handle)
    }

    pub(super) fn spawn_pipeline_locked(&self) -> Result<()> {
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
    pub(super) fn live_cmd_tx(&self) -> Option<Sender<PipelineCommand>> {
        let mut rt = self.runtime.lock();
        reap_dead_pipeline(&mut rt);
        rt.as_ref().map(|r| r.cmd_tx.clone())
    }

    pub(super) fn stop_pipeline_locked(&self) {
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
    pub(super) fn set_replay_enabled_inner(&self, enabled: bool, persist: bool) -> Result<()> {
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

    /// "Off until the next game": nothing is recorded until another game starts.
    pub fn pause_until_next_game(&self) -> Result<()> {
        self.set_paused(true)
    }

    /// Stops the recorder and starts it again ([`lumaclip_core::HealthFix::RestartRecorder`]).
    pub fn restart(&self) -> Result<()> {
        let _guard = self.lifecycle_lock.lock();
        self.stop_pipeline_locked();
        self.spawn_pipeline_locked()
    }

    /// Writes the last `secs` seconds of the buffer to a temporary file, for "Play the last
    /// 10 seconds": the proof that it is recording. It does not go in the Library, and
    /// nothing is tidied or announced.
    pub fn proof_clip_blocking(&self, _secs: u32) -> Result<PathBuf> {
        Err(anyhow!("not available yet"))
    }

    pub fn details(&self) -> RecorderDetails {
        RecorderDetails::default()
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
        tel.health = self.judge_health(&tel);
        tel
    }

    /// See [`crate::health`]. The capture thread does not feed the vitals everywhere yet,
    /// so what it does not say is taken from the status it writes.
    fn judge_health(&self, tel: &DaemonTelemetry) -> RecorderHealth {
        let target = self.config.read().buffer.replay_duration_secs;
        let mut facts = self.vitals.facts(tel.replay_enabled, target, tel.buffered_secs);
        facts.game = facts.game.or_else(|| tel.active_game.clone());
        facts.paused |= tel.state == RecorderState::Paused;
        if tel.state == RecorderState::PrivacyBlanked && facts.private_window.is_none() {
            facts.private_window = Some("a private window".into());
        }
        judge(&facts)
    }

    pub fn shutdown(&self) {
        let _guard = self.lifecycle_lock.lock();
        self.stop_pipeline_locked();
        self.ui_notifier.waiting.finish();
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
pub(super) fn reap_dead_pipeline(rt: &mut Option<PipelineRuntime>) -> bool {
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
pub(super) fn mark_pipeline_dead(telemetry: &RwLock<DaemonTelemetry>) {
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

/// Longest time the global hotkeys stay released for a hotkey capture.
pub(super) const HOTKEY_SUSPEND_MAX: Duration = Duration::from_secs(30);
