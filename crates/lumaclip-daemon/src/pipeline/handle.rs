//! The recorder as the rest of the program sees it: start, stop, commands, status.
//!
//! Nothing here may wait without end for the recorder's thread: a driver can hold that one
//! for minutes, and the window, the keys and the end of LumaClip must go on without it.

use super::*;
use crate::health::{nothing_to_save, problem, why_not_now, Facts, Known};
use lumaclip_core::{HealthFix, HealthProblem};

/// So long the recorder's thread gets to hand over what is there, and to end.
const RECORDER_ENDS_WITHIN: Duration = Duration::from_secs(10);
/// A long replay on a slow drive takes minutes.
const SAVE_REPLY_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Longer than the recorder itself waits for a drive that was asleep.
const FOOTAGE_REPLY_TIMEOUT: Duration = Duration::from_secs(30);
/// The page of the first start asks for it again while it is open.
const TRIAL_LASTS: Duration = Duration::from_secs(90);

pub enum PipelineCommand {
    SaveReplay {
        duration_secs: Option<u32>,
        reply: Option<Sender<Result<(String, PathBuf)>>>,
    },
    /// The footage of the last `secs`, for [`RecorderHandle::proof_clip_blocking`].
    Proof {
        secs: u32,
        reply: Sender<Result<ReplayOrder>>,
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
    PauseUntilNextGame,
    ToggleManualRecord,
    UpdateConfig(Box<AppConfig>),
    /// A trial has begun or ended.
    Trial,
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
    /// Everything that the recorder's thread gets. It outlives that thread.
    pub(super) shared: Shared,
    pub(super) runtime: Mutex<Option<PipelineRuntime>>,
    pub(super) lifecycle_lock: Mutex<()>,
    pub(super) hotkey_suspend_gen: Arc<AtomicU64>,
    /// This PC cannot record: other settings would not change that.
    pub(super) has_given_up: Arc<AtomicBool>,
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
        let is_on = config.replay_enabled;
        let telemetry = Arc::new(RwLock::new(at_rest(&config, is_on, Vec::new())));
        let config = Arc::new(RwLock::new(config));
        let ui = start_save_services(ui_tx, &paths, &config, &telemetry);
        let shared = Shared {
            paths: paths.clone(),
            config: Arc::clone(&config),
            telemetry: Arc::clone(&telemetry),
            vitals: Arc::default(),
            details: Arc::default(),
            save_workers: Arc::default(),
            trial_until: Arc::default(),
            ui,
        };
        let handle = Self {
            paths,
            telemetry,
            config,
            clips_in_use: shared.ui.clips_in_use.clone(),
            thumbnails: shared.ui.thumbnails.clone(),
            shared,
            runtime: Mutex::new(None),
            lifecycle_lock: Mutex::new(()),
            hotkey_suspend_gen: Arc::new(AtomicU64::new(0)),
            has_given_up: Arc::default(),
        };

        // Only now, with nothing being recorded, is a replay from before a power cut not
        // needed by anybody.
        let clearing = handle.clear_old_replays();
        if is_on {
            let _guard = handle.lifecycle_lock.lock();
            handle.spawn_pipeline_locked(clearing)?;
        }

        Ok(handle)
    }

    /// The file of the replay goes when LumaClip ends, and when it crashes. Only when the
    /// whole PC goes down is it left behind, and it is large.
    fn clear_old_replays(&self) -> Option<JoinHandle<()>> {
        let used = resolve_ring_path(&self.config.read(), &self.paths);
        let usual = self.paths.ring_file.clone();
        let clear = move || {
            for file in [used, usual] {
                if std::fs::remove_file(&file).is_ok() {
                    tracing::info!("An old replay was deleted: {}", file.display());
                }
            }
        };
        thread::Builder::new().name("lumaclip-old-replay".into()).spawn(clear).ok()
    }

    /// `before`: what has to be done before the replay gets its file.
    pub(super) fn spawn_pipeline_locked(&self, before: Option<JoinHandle<()>>) -> Result<()> {
        {
            let mut rt = self.runtime.lock();
            if !reap_dead_pipeline(&mut rt) && rt.is_some() {
                return Ok(());
            }
        }

        let (cmd_tx, cmd_rx) = bounded(64);
        let stop_flag = Arc::new(AtomicBool::new(false));
        self.has_given_up.store(false, Ordering::Relaxed);
        self.show_at_rest(true);

        let (shared, stop) = (self.shared.clone(), Arc::clone(&stop_flag));
        let has_given_up = Arc::clone(&self.has_given_up);
        let worker = thread::Builder::new()
            .name("lumaclip-capture-pipeline".into())
            .spawn(move || {
                let run = std::panic::AssertUnwindSafe(|| {
                    run_pipeline_thread(shared.clone(), cmd_rx, Arc::clone(&stop), before)
                });
                let why = match std::panic::catch_unwind(run) {
                    Ok(Ok(())) => return,
                    Ok(Err(why)) => {
                        has_given_up.store(true, Ordering::Relaxed);
                        why
                    }
                    Err(payload) => {
                        tracing::error!("The recorder crashed: {}", panic_text(payload.as_ref()));
                        let text = "The recorder stopped because of an error in LumaClip.";
                        problem("recorder_crashed", "", text, Some(HealthFix::RestartRecorder))
                    }
                };
                mark_pipeline_dead(&shared, &stop, why);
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

    /// Hands a command to the recorder. An error says why it could not, in the user's words.
    fn tell(&self, command: PipelineCommand) -> Result<()> {
        let commands = self.live_cmd_tx().ok_or_else(|| anyhow!(why_not_now(&self.facts())))?;
        // Its queue is only full when it hangs.
        commands.try_send(command).map_err(|_| no_answer())
    }

    /// Ends the recorder's thread. `is_on`: Instant Replay is not switched off by this.
    pub(super) fn stop_pipeline_locked(&self, is_on: bool) {
        let Some(rt) = self.runtime.lock().take() else { return };
        // From here on the thread says nothing about itself any more, so that the light is
        // right at once, however long the end takes.
        rt.stop_flag.store(true, Ordering::Relaxed);
        self.show_at_rest(is_on);
        let _ = rt.cmd_tx.try_send(PipelineCommand::Shutdown);
        let deadline = Instant::now() + RECORDER_ENDS_WITHIN;
        while !rt.worker.is_finished() {
            if Instant::now() >= deadline {
                tracing::error!("The recorder's thread does not end; LumaClip goes on without it");
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
        let _ = rt.worker.join();
    }

    /// Nothing is recorded, for no reason that is worth a word.
    fn show_at_rest(&self, is_on: bool) {
        {
            let mut tel = self.telemetry.write();
            let warnings = std::mem::take(&mut tel.hotkey_warnings);
            *tel = at_rest(&self.config.read(), is_on, warnings);
        }
        *self.shared.vitals.known.lock() = Known::default();
        self.shared.vitals.set_capturing(false);
        *self.shared.details.lock() = RecorderDetails::default();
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
            self.spawn_pipeline_locked(None)?;
        } else {
            self.stop_pipeline_locked(false);
            // Also when its thread had ended by itself.
            self.show_at_rest(false);
        }

        self.shared.ui.notify(DaemonUiEvent::ReplayToggled { enabled });
        Ok(())
    }

    pub fn save_replay_blocking(&self, duration_secs: Option<u32>) -> Result<(String, String)> {
        let (tx, rx) = bounded(1);
        self.tell(PipelineCommand::SaveReplay { duration_secs, reply: Some(tx) })?;
        answer(&rx, SAVE_REPLY_TIMEOUT)
    }

    pub fn capture_test_clip_blocking(&self, secs: u32) -> Result<(String, String)> {
        // A test clip needs the pipeline running, but it must not permanently turn Instant
        // Replay on for a user who left it off: switch it on for this run only (nothing is
        // written to the config file) and switch it back afterwards.
        let was_enabled = self.config.read().replay_enabled;
        if !self.telemetry_snapshot().replay_enabled || self.live_cmd_tx().is_none() {
            self.set_replay_enabled_inner(true, was_enabled)?;
        }
        let (tx, rx) = bounded(1);
        let result = self
            .tell(PipelineCommand::CaptureTestClip { secs, reply: tx })
            .and_then(|()| answer(&rx, FOOTAGE_REPLY_TIMEOUT * 2));
        if !was_enabled {
            if let Err(e) = self.set_replay_enabled_inner(false, false) {
                tracing::warn!("Could not restore Instant Replay OFF after test clip: {e:#}");
            }
        }
        result
    }

    pub fn send_save_replay(&self, duration_secs: Option<u32>) {
        let save = PipelineCommand::SaveReplay { duration_secs, reply: None };
        if self.tell(save).is_err() {
            // A save hotkey that does nothing must say so instead of failing silently.
            let message = nothing_to_save(&self.facts());
            self.shared.ui.notify(DaemonUiEvent::NothingToSave { message });
        }
    }

    /// Takes a screenshot and waits until it is saved: its id and the PNG's path.
    pub fn take_screenshot_blocking(&self) -> Result<(String, String)> {
        let (tx, rx) = bounded(1);
        self.tell(PipelineCommand::TakeScreenshot { reply: Some(tx) })?;
        answer(&rx, SCREENSHOT_REPLY_TIMEOUT)
    }

    /// Takes a screenshot without waiting (hotkey, tray menu). Success and failure both
    /// come back as UI events.
    pub fn send_take_screenshot(&self) {
        if let Err(why) = self.tell(PipelineCommand::TakeScreenshot { reply: None }) {
            // A hotkey that does nothing must say so instead of failing silently.
            let message = format!("No picture was taken: {why}");
            self.shared.ui.notify(DaemonUiEvent::PipelineError { message });
        }
    }

    pub fn drop_marker(&self, label: Option<String>) -> Result<()> {
        self.tell(PipelineCommand::DropMarker { label })
    }

    pub fn toggle_manual_record(&self) -> Result<()> {
        self.tell(PipelineCommand::ToggleManualRecord)
    }

    pub fn set_paused(&self, paused: bool) -> Result<()> {
        self.tell(PipelineCommand::SetPaused(paused))
    }

    /// "Off until the next game": nothing is recorded until another game starts, or this one
    /// is started again.
    pub fn pause_until_next_game(&self) -> Result<()> {
        self.tell(PipelineCommand::PauseUntilNextGame)
    }

    /// Stops the recorder and starts it again with the settings as they are saved
    /// ([`lumaclip_core::HealthFix::RestartRecorder`]). A recording under way ends and is
    /// saved; what was in the replay is gone.
    pub fn restart(&self) -> Result<()> {
        let _guard = self.lifecycle_lock.lock();
        if !self.config.read().replay_enabled {
            return Err(anyhow!("Instant Replay is off."));
        }
        self.stop_pipeline_locked(true);
        self.spawn_pipeline_locked(None)?;
        self.shared.ui.notify(DaemonUiEvent::StatusChanged);
        Ok(())
    }

    /// Records the main screen as if it were a game, for the page of the first start: there
    /// the user can see that it works. It ends when a game is found, with `false`, and 90
    /// seconds after the last `true`. No setting is changed by it.
    pub fn trial_recording(&self, on: bool) -> Result<()> {
        if on && !self.config.read().replay_enabled {
            return Err(anyhow!("Instant Replay is off."));
        }
        *self.shared.trial_until.lock() = on.then(|| Instant::now() + TRIAL_LASTS);
        match self.live_cmd_tx() {
            Some(_) => self.tell(PipelineCommand::Trial),
            // It has nothing to end.
            None if !on => Ok(()),
            None => Err(anyhow!(why_not_now(&self.facts()))),
        }
    }

    /// Writes the last `secs` seconds of the buffer to a temporary file, for "Play the last
    /// 10 seconds": the proof that it is recording. It does not go in the Library, and
    /// nothing is tidied or announced.
    pub fn proof_clip_blocking(&self, secs: u32) -> Result<PathBuf> {
        let (tx, rx) = bounded(1);
        self.tell(PipelineCommand::Proof { secs, reply: tx })?;
        let footage = rx.recv_timeout(FOOTAGE_REPLY_TIMEOUT).map_err(|_| no_answer())??;
        let cfg = self.config.read().clone();
        write_proof(footage, &self.paths, &cfg)
    }

    pub fn details(&self) -> RecorderDetails {
        self.shared.details.lock().clone()
    }

    pub fn update_config(&self, new_cfg: AppConfig) -> Result<()> {
        new_cfg.check_changed_paths(&self.config.read())?;
        new_cfg.save(&self.paths.config_file)?;
        let prev_enabled = self.config.read().replay_enabled;
        let next_enabled = new_cfg.replay_enabled;
        *self.config.write() = new_cfg.clone();

        if prev_enabled != next_enabled {
            self.set_replay_enabled(next_enabled)?;
        } else if self.live_cmd_tx().is_some() {
            self.tell(PipelineCommand::UpdateConfig(Box::new(new_cfg)))?;
        } else if next_enabled && !self.has_given_up.load(Ordering::Relaxed) {
            // Config says ON but the pipeline thread died earlier: bring it back.
            let _guard = self.lifecycle_lock.lock();
            self.spawn_pipeline_locked(None)?;
        }

        self.shared.ui.notify(DaemonUiEvent::ReloadHotkeys);
        Ok(())
    }

    /// Adds a non-game executable to `video.ignored_game_executables` and persists/applies immediately
    /// so LumaClip stops recording it at once.
    pub fn ignore_game_exe(&self, exe_name: String) -> Result<()> {
        let requested = exe_name.trim().trim_matches('"').trim().to_string();
        if requested.is_empty() {
            return Err(anyhow!("There is no name of a program."));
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
                "Windows does not say which program this is, so it cannot be put on the list \"Never record these games\". Add a part of its window title to \"Leave the picture out while these are in front\" in Settings instead."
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
        self.shared.ui.notify(DaemonUiEvent::HotkeysSuspended { suspended });
        if suspended {
            let latest = Arc::clone(&self.hotkey_suspend_gen);
            let notifier = self.shared.ui.clone();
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
        retry_unsaved_recordings(&cfg, &self.paths, &self.shared.ui)
    }

    pub fn set_hotkey_warnings(&self, warnings: Vec<String>) {
        self.telemetry.write().hotkey_warnings = warnings;
    }

    pub fn telemetry_snapshot(&self) -> DaemonTelemetry {
        let mut tel = self.telemetry.read().clone();
        tel.daemon_ram_mb = current_process_ram_mb();
        // Kept apart from the rest: a save outlives the recorder thread that started it.
        tel.saves_in_progress = self.shared.ui.saves_in_progress();
        tel.health = judge(&self.facts_of(&tel));
        tel
    }

    /// What the light is made of: see [`crate::health`].
    fn facts(&self) -> Facts {
        self.facts_of(&self.telemetry.read())
    }

    fn facts_of(&self, tel: &DaemonTelemetry) -> Facts {
        let target = self.config.read().buffer.replay_duration_secs;
        self.shared.vitals.facts(tel.replay_enabled, target, tel.buffered_secs)
    }

    /// Ends the recorder, and waits for the saves that are under way.
    pub fn shutdown(&self) {
        let _guard = self.lifecycle_lock.lock();
        self.stop_pipeline_locked(self.config.read().replay_enabled);
        for save in std::mem::take(&mut *self.shared.save_workers.lock()) {
            let _ = save.join();
        }
        self.shared.ui.waiting.finish();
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

/// The status while nothing is recorded.
fn at_rest(cfg: &AppConfig, is_on: bool, hotkey_warnings: Vec<String>) -> DaemonTelemetry {
    DaemonTelemetry {
        state: if is_on { RecorderState::Idle } else { RecorderState::Off },
        capture_mode: cfg.video.capture_mode,
        fps: cfg.video.fps,
        codec: cfg.video.codec,
        replay_enabled: is_on,
        audio_peak_db: -96.0,
        hotkey_warnings,
        ..Default::default()
    }
}

/// The recorder's thread has ended although nobody stopped it. Instant Replay stays switched
/// on: the light says that nothing is recorded, and why.
pub(super) fn mark_pipeline_dead(shared: &Shared, stop: &AtomicBool, why: HealthProblem) {
    tracing::error!("The recorder has stopped: {}", why.text);
    {
        let mut tel = shared.telemetry.write();
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let warnings = std::mem::take(&mut tel.hotkey_warnings);
        *tel = at_rest(&shared.config.read(), true, warnings);
    }
    *shared.vitals.known.lock() = Known { failures: vec![why], ..Known::default() };
    shared.vitals.set_capturing(false);
    shared.ui.notify(DaemonUiEvent::StatusChanged);
}

fn no_answer() -> anyhow::Error {
    anyhow!("The recorder does not answer.")
}

/// Waits for the clip or the picture that was asked for: its id and its file.
fn answer(reply: &Receiver<Result<(String, PathBuf)>>, within: Duration) -> Result<(String, String)> {
    let (id, path) = reply.recv_timeout(within).map_err(|_| no_answer())??;
    Ok((id, path.to_string_lossy().into_owned()))
}

/// Longest time the global hotkeys stay released for a hotkey capture.
pub(super) const HOTKEY_SUSPEND_MAX: Duration = Duration::from_secs(30);
