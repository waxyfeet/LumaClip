//! The capture thread: finds the game, takes its picture, encodes it and hands it to the replay ring.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CapturePixelFormat {
    Dxgi(i32),
    Wgc(i32),
}

pub(super) enum ActiveCapturer {
    Wgc {
        cap: WgcWindowCapturer,
        hwnd_raw: isize,
    },
    Dxgi(DxgiOutputCapturer),
}

impl ActiveCapturer {
    pub(super) fn color_epoch(&self) -> ColorSpaceEpoch {
        match self {
            Self::Wgc { cap, .. } => cap.color_epoch(),
            Self::Dxgi(cap) => cap.color_epoch(),
        }
    }

    pub(super) fn pixel_format(&self) -> CapturePixelFormat {
        match self {
            Self::Wgc { cap, .. } => CapturePixelFormat::Wgc(cap.pixel_format().0),
            Self::Dxgi(cap) => CapturePixelFormat::Dxgi(cap.pixel_format().0),
        }
    }

    pub(super) fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Wgc { cap, .. } => cap.dimensions(),
            Self::Dxgi(cap) => cap.dimensions(),
        }
    }

    pub(super) fn mode(&self) -> CaptureMode {
        match self {
            Self::Wgc { .. } => CaptureMode::WgcGameWindow,
            Self::Dxgi(_) => CaptureMode::DxgiMonitor,
        }
    }

    pub(super) fn acquire_latest_texture(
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
    pub(super) fn frame_serial(&self) -> u64 {
        match self {
            Self::Wgc { cap, .. } => cap.frame_serial(),
            Self::Dxgi(cap) => cap.frame_serial(),
        }
    }

    /// The recording's frame rate changed. Game-window capture asks Windows for frames at
    /// about that rate; Full Monitor capture takes what is there on every tick.
    pub(super) fn set_target_fps(&mut self, fps: u32) {
        if let Self::Wgc { cap, .. } = self {
            cap.set_target_fps(fps);
        }
    }
}

#[derive(Clone)]
pub(super) struct StickyGame {
    pub(super) hwnd_raw: isize,
    pub(super) name: String,
}

/// A break between two captured frames longer than this ends the open GOP (same length as
/// the muxer's splice threshold, so the break is then cut out of saved clips).
pub(super) const CAPTURE_GAP_SEAL_US: i64 = 2_000_000;

/// Where to end the open GOP when the next frame arrives long after the last one; `None`
/// for normal frame pacing.
pub(super) fn capture_gap_seal_end(last_pts_us: i64, last_duration_us: i64, next_pts_us: i64) -> Option<i64> {
    let end_us = last_pts_us + last_duration_us.max(0);
    (next_pts_us - end_us > CAPTURE_GAP_SEAL_US).then_some(end_us)
}

/// A manual recording is refused when its spill folder has less free space than this.
pub(super) const MANUAL_RECORD_MIN_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Folder for manual-recording spill files: the user's Temporary Buffer Folder when one is
/// set (the setting exists precisely to keep large temporary files off a small system
/// drive), otherwise the app cache folder.
pub(super) fn manual_spill_dir(cfg: &AppConfig, paths: &LumaClipPaths) -> PathBuf {
    cfg.buffer
        .ring_dir
        .clone()
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| paths.cache_dir.clone())
}

/// Removes a ring file that is no longer in use, unless it is the same file as the active
/// ring under another spelling (`D:\\Buf` vs `d:\\buf\\`): comparing the typed paths alone
/// would delete the live ring out from under the recorder. Returns true when nothing is left
/// to clean up.
pub(super) fn remove_stale_ring_file(stale: &Path, active: Option<&Path>) -> bool {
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

pub(super) fn resolve_ring_path(cfg: &AppConfig, paths: &LumaClipPaths) -> PathBuf {
    cfg.buffer
        .ring_dir
        .as_ref()
        .map(|d| d.join("ring.luma"))
        .unwrap_or_else(|| paths.ring_file.clone())
}

pub(super) fn spawn_ring_io_thread(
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

pub(super) fn sdr_white_for_epoch(epoch: ColorSpaceEpoch) -> f32 {
    match epoch {
        ColorSpaceEpoch::HdrRec2020Pq {
            sdr_white_level_nits,
            ..
        } => sdr_white_level_nits,
        ColorSpaceEpoch::SdrRec709 => 80.0,
    }
}

pub(super) struct ActivePipeline {
    pub(super) capturer: ActiveCapturer,
    pub(super) shader_pipe: Option<ColorConvertPipeline>,
    pub(super) encoder: Option<NvencEncoder>,
    pub(super) seq_header: Vec<u8>,
    pub(super) out_w: u32,
    pub(super) out_h: u32,
    pub(super) use_p010: bool,
    pub(super) current_epoch: ColorSpaceEpoch,
    pub(super) current_pixel_format: CapturePixelFormat,
    pub(super) encode_params: lumaclip_core::ResolvedEncodeParams,
    pub(super) pacer: CfrFramePacer,
    pub(super) audio_mgr: AudioCaptureManager,
    pub(super) audio_tx: Sender<EncodedAudioPacket>,
    pub(super) audio_rx: Receiver<EncodedAudioPacket>,
    pub(super) first_video_pts_us: Option<i64>,
    pub(super) cur_video: Vec<StoredVideoPacket>,
    pub(super) cur_audio: Vec<StoredAudioPacket>,
    pub(super) cur_markers: Vec<HighlightMarker>,
    pub(super) cur_gop_start_us: i64,
    pub(super) needs_gpu_rebuild: bool,
    /// `ActiveCapturer::frame_serial` of the picture that was converted last. While the
    /// capturer still reports it, the converted frame is encoded again as it is.
    pub(super) converted_serial: Option<u64>,
    /// A sample for the HDR brightness histogram was due on a tick that converted
    /// nothing; the next conversion takes it.
    pub(super) hist_owed: bool,
}

impl ActivePipeline {
    pub(super) fn start(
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

pub(super) struct TestCaptureState {
    pub(super) target_secs: u32,
    pub(super) target_frames: u32,
    pub(super) encoded_frames: u32,
    pub(super) deadline: Instant,
    pub(super) reply: Sender<Result<(String, PathBuf)>>,
}

pub(super) fn ring_bitrate_hint_kbps(cfg: &AppConfig) -> u32 {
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

pub(super) fn run_pipeline_thread(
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
            None => match sp.convert(&src_tex, ap.current_epoch, hist_due) {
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

pub(super) fn can_start_manual_recording(has_sticky_game: bool, allow_desktop_recording: bool) -> bool {
    has_sticky_game || allow_desktop_recording
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finalize_manual_recording(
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
                    .and_then(|sp| sp.take_light_sample())
                    .map(|sample| sample.stats)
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
pub(super) fn slot_to_encode_again(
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
pub(super) fn flush_current_gop(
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
            .and_then(|sp| sp.take_light_sample())
            .map(|sample| sample.stats)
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
pub(super) fn rebuild_gpu_stack(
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

/// Consecutive encoder failures before retries are spaced out / the user is told.
pub(super) const ENCODER_FAILURES_BEFORE_BACKOFF: u32 = 3;
pub(super) const ENCODER_FAILURES_BEFORE_NOTICE: u32 = 6;

/// Delay before the next NVENC rebuild after `failures` consecutive failures
/// (none for the first few, then 250 ms doubling up to 5 s).
pub(super) fn encoder_retry_delay(failures: u32) -> Duration {
    if failures < ENCODER_FAILURES_BEFORE_BACKOFF {
        return Duration::ZERO;
    }
    let exp = (failures - ENCODER_FAILURES_BEFORE_BACKOFF).min(5);
    Duration::from_millis((250u64 << exp).min(5_000))
}

pub(super) fn note_encoder_failure(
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
