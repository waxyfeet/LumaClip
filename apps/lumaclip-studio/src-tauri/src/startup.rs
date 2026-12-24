//! What happens before there is a window: one instance only, the log, the crash record, the messages that need no window.

use crate::*;

pub(crate) struct OwnedMutexHandle(HANDLE);

impl Drop for OwnedMutexHandle {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub(crate) fn show_warning(msg: &str) {
    let wide_msg: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(wide_msg.as_ptr()),
            w!("LumaClip"),
            MB_OK | MB_ICONWARNING,
        );
    }
}

pub(crate) fn show_fatal_error(msg: &str) {
    let wide_msg: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(wide_msg.as_ptr()),
            w!("LumaClip Error"),
            MB_OK | MB_ICONERROR,
        );
    }
}

pub(crate) fn acquire_single_instance_mutex(wake_existing: bool) -> Option<OwnedMutexHandle> {
    unsafe {
        match CreateMutexW(None, false, w!("Local\\LumaClipMutex")) {
            Ok(handle) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(handle);
                    if wake_existing {
                        let wm_show = RegisterWindowMessageW(tray::WAKE_STUDIO_MSG_NAME);
                        if wm_show != 0 {
                            let _ =
                                PostMessageW(HWND_BROADCAST, wm_show, WPARAM(0), LPARAM(0));
                        }
                        if let Ok(hwnd) = FindWindowW(None, w!("LumaClip")) {
                            if !hwnd.0.is_null() {
                                let _ = ShowWindow(hwnd, SW_RESTORE);
                                let _ = SetForegroundWindow(hwnd);
                            }
                        }
                    }
                    return None;
                }
                Some(OwnedMutexHandle(handle))
            }
            Err(_) => Some(OwnedMutexHandle(HANDLE::default())),
        }
    }
}

/// Removes per-clip editor cache folders (audio previews, filmstrip, proxy video) whose clip
/// is no longer in the catalog - auto-cleanup and files deleted in Explorer left them behind.
pub(crate) fn sweep_orphan_previews(previews_dir: &Path, catalog: &ClipCatalog) -> usize {
    let Ok(known_ids) = catalog.all_clip_ids() else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(previews_dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter(|e| !known_ids.contains(e.file_name().to_string_lossy().as_ref()))
        .filter(|e| std::fs::remove_dir_all(e.path()).is_ok())
        .count()
}

/// Corrects the codec label of Library entries from earlier versions, in the background,
/// a little after start ([`ClipCatalog::backfill_exact_codecs`]). The label is shown in
/// the editor's header, which reads it when a clip is opened. One short ffprobe run per
/// clip, at below-normal priority, once: about a minute and a half for a thousand clips.
pub(crate) fn spawn_codec_backfill(db_file: PathBuf, ffmpeg_override: Option<PathBuf>) {
    let _ = std::thread::Builder::new()
        .name("lumaclip-codec-labels".into())
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(10));
            let Ok(ffmpeg) = resolve_ffmpeg_binary(ffmpeg_override.as_deref()) else {
                return;
            };
            let Ok(catalog) = ClipCatalog::open(&db_file) else {
                return;
            };
            match catalog.backfill_exact_codecs(|file| probe_video_codec_name(&ffmpeg, file)) {
                Ok(0) => {}
                Ok(changed) => {
                    tracing::info!("Corrected the codec label of {changed} Library clip(s)")
                }
                Err(e) => tracing::warn!("Could not check Library codec labels: {e:#}"),
            }
        });
}

pub(crate) fn init_gui_file_logging(paths: &LumaClipPaths) {
    let log_path = paths.data_dir.join("lumaclip.log");
    let _ = std::fs::create_dir_all(&paths.data_dir);
    // Rotate instead of truncating: the previous session's log (including a panic record
    // written just before a crash) is exactly what a diagnostics export needs.
    let too_big = std::fs::metadata(&log_path)
        .map(|m| m.len() > 2 * 1024 * 1024)
        .unwrap_or(false);
    if too_big {
        let prev_path = paths.data_dir.join("lumaclip.prev.log");
        let _ = std::fs::remove_file(&prev_path);
        if std::fs::rename(&log_path, &prev_path).is_err() {
            let _ = std::fs::copy(&log_path, &prev_path);
            let _ = std::fs::write(&log_path, b"");
        }
    }
    let file_res = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path);
    if let Ok(file) = file_res {
        let _ = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt().try_init();
    }
}

pub(crate) fn install_panic_hook(log_file: PathBuf) {
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<non-string panic payload>".to_string()
        };
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown location>".to_string());
        let current = std::thread::current();
        let thread_name = current.name().unwrap_or("<unnamed>");
        let timestamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let backtrace = std::backtrace::Backtrace::force_capture();

        let entry = format!(
            "\n[PANIC] {timestamp} thread='{thread_name}' at {location}: {payload}\nBacktrace:\n{backtrace}\n"
        );

        tracing::error!(
            thread = thread_name,
            location = %location,
            payload = %payload,
            "Unhandled Rust panic captured"
        );
        if let Some(parent) = log_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_file)
        {
            use std::io::Write;
            let _ = f.write_all(entry.as_bytes());
            let _ = f.flush();
        }
        prev_hook(info);
    }));
}

pub(crate) fn spawn_ui_stall_watchdog(
    app_handle: AppHandle,
    recorder: Arc<RecorderHandle>,
    shutting_down: Arc<AtomicBool>,
) {
    let _ = std::thread::Builder::new()
        .name("lumaclip-ui-watchdog".into())
        .spawn(move || {
            while !shutting_down.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(1500));
                if shutting_down.load(Ordering::Relaxed) {
                    break;
                }
                let ack = Arc::new(AtomicBool::new(false));
                let ack_cb = Arc::clone(&ack);
                let sent_at = Instant::now();
                if app_handle
                    .run_on_main_thread(move || {
                        ack_cb.store(true, Ordering::Release);
                    })
                    .is_err()
                {
                    continue;
                }

                let mut warned = false;
                while !ack.load(Ordering::Acquire) && !shutting_down.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    let elapsed_ms = sent_at.elapsed().as_millis();
                    if elapsed_ms >= 2000 && !warned {
                        warned = true;
                        let tel = recorder.telemetry_snapshot();
                        tracing::warn!(
                            "MAIN_THREAD_STALL elapsed_ms={} state={:?} active_game={:?}",
                            elapsed_ms,
                            tel.state,
                            tel.active_game
                        );
                    }
                }
                if warned && ack.load(Ordering::Acquire) {
                    tracing::warn!(
                        "MAIN_THREAD_RECOVERED total_stall_ms={}",
                        sent_at.elapsed().as_millis()
                    );
                }
            }
        });
}
