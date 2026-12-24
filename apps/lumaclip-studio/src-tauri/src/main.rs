#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(all(not(debug_assertions), dev))]
compile_error!("Release builds must enable Tauri `custom-protocol` feature so frontend assets are embedded instead of loading localhost:1420.");

mod autostart;
mod catalogue_copy;
mod commands;
mod diagnostics;
mod drag_out;
mod events;
mod jobs;
mod keys;
mod light;
mod log_file;
mod main_window;
mod media_server;
mod redact;
mod sessions;
mod sounds;
mod startup;
mod state;
mod tray;
mod tray_menu;
mod usage;

use autostart::*;
use startup::*;
use state::*;

use lumaclip_audio::{list_input_devices, AudioDeviceInfo};
use lumaclip_capture::{probe_system_hardware, HardwareCapabilities};
use lumaclip_core::{
    chrono, is_safe_id, resolve_storage_layout, unreachable_clips, AppConfig, AudioTrackMeta,
    ClipHold, PlaySession, SessionGap,
    ClipCatalog, ClipCodec, ClipOrigin,
    ClipOverwriteUpdate, ClipQuery, ClipRecord, ConfirmedDelete, DaemonTelemetry,
    DiscordWebhookTarget, HighlightMarker, LumaClipPaths, PerSecondNitSample, UnreachablePlace,
};
use lumaclip_daemon::{
    list_unsaved_recordings, smoke_test::run_smoke_test, DaemonUiEvent, RecorderHandle,
};
use lumaclip_export::{
    compute_crop_rect, compute_discord_fit_plan, compute_kept_segments_ms,
    copy_file_to_clipboard, count_audio_streams, delete_original_after_trim,
    extract_audio_tracks_and_peaks, probe_video_codec_name, resolve_ffmpeg_binary,
    generate_filmstrip_frames, generate_preview_proxy, generate_tonemapped_thumbnail,
    grab_still_frame_to_clipboard, probe_ffmpeg_status, replace_file_with_rollback,
    run_export_cancellable,
    shrink::{run_shrink_cancellable, ShrinkRequest, ShrinkStrength},
    try_load_cached_audio_tracks_and_peaks, try_load_cached_filmstrip_frames, AudioTrackPreview,
    CropSettings, DiscordFitPlan, EditOptions, ExportMode, ExportRequest, ExportResult,
    OutputOptions,
    ToneMapParams, TrackMixSetting,
};
use lumaclip_upload::{
    delete_secret, load_secret, save_secret, upload_to_discord_webhook,
    validate_discord_webhook_url,
};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, State};
use uuid::Uuid;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, HANDLE, HWND, LPARAM,
    WPARAM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_ANY,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, ShellExecuteW, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, MessageBoxW, PostMessageW, RegisterWindowMessageW, ASFW_ANY,
    HWND_BROADCAST, MB_ICONERROR, MB_ICONWARNING, MB_OK, SW_SHOWNORMAL,
};

fn main() {
    // Required by Windows 11 for IDXGIOutput5::DuplicateOutput1 (HDR) & crisp WGC capture
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let args: Vec<String> = std::env::args().collect();

    // Headless live GPU smoke test mode: `LumaClip.exe --smoke-test 4` (zero WebView2!)
    if let Some(pos) = args.iter().position(|a| a == "--smoke-test") {
        tracing_subscriber::fmt().init();
        let Some(_instance_guard) = acquire_single_instance_mutex(false) else {
            eprintln!("Another LumaClip instance is already running");
            std::process::exit(1);
        };
        let secs: u64 = args
            .get(pos + 1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(4);
        let paths = match LumaClipPaths::resolve() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("Failed to resolve LumaClip paths: {e:#}");
                std::process::exit(1);
            }
        };
        let cfg = match AppConfig::load_or_create(&paths.config_file, paths.default_clips_dir.clone()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("Failed to load LumaClip config: {e:#}");
                std::process::exit(1);
            }
        };
        if let Err(e) = run_smoke_test(paths, cfg, secs) {
            eprintln!("Smoke test failed: {e:#}");
            std::process::exit(1);
        }
        return;
    }

    let minimized = args.iter().any(|a| a == "--minimized");
    let Some(_instance_guard) = acquire_single_instance_mutex(!minimized) else {
        return;
    };

    // Prevent Windows 11 EcoQoS / Chromium occlusion throttling from freezing WebView2 while behind a fullscreen game
    if std::env::var_os("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").is_none() {
        std::env::set_var(
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
            "--disable-features=UseEcoQoSForBackgroundProcess,CalculateNativeWinOcclusion --disable-background-timer-throttling --disable-renderer-backgrounding",
        );
    }

    let paths = match LumaClipPaths::resolve() {
        Ok(p) => p,
        Err(e) => {
            show_fatal_error(&format!(
                "Failed to initialize LumaClip directories:\n{e:#}"
            ));
            std::process::exit(1);
        }
    };

    log_file::start(&paths.data_dir);
    install_panic_hook(paths.data_dir.join(log_file::LOG));
    tracing::info!(
        "LumaClip {} starts (commit: {})",
        env!("CARGO_PKG_VERSION"),
        commands::shell::COMMIT.unwrap_or("not known")
    );

    let config = match AppConfig::load_or_recover(&paths.config_file, paths.default_clips_dir.clone())
    {
        Ok(loaded) => {
            for note in &loaded.notes {
                tracing::warn!("Config load: {note}");
            }
            // A reset settings file is a one-time event worth interrupting for; an unplugged
            // clips drive is not (it would nag on every login) and is only logged.
            if loaded.config_was_reset {
                show_warning(&loaded.notes.join("\n\n"));
            }
            loaded.config
        }
        Err(e) => {
            show_fatal_error(&format!(
                "Failed to load LumaClip configuration ({}):\n{e:#}",
                paths.config_file.display()
            ));
            std::process::exit(1);
        }
    };

    let db = match catalogue_copy::open_or_recover(&paths) {
        Ok((catalog, notes)) => {
            for note in &notes {
                tracing::warn!("Clip catalogue: {note}");
            }
            if !notes.is_empty() {
                show_warning(&notes.join("\n\n"));
            }
            catalog
        }
        Err(e) => {
            show_fatal_error(&format!(
                "Failed to open LumaClip clip catalog ({}):\n{e:#}",
                paths.db_file.display()
            ));
            std::process::exit(1);
        }
    };

    let rt = match tokio::runtime::Runtime::new() {
        Ok(r) => r,
        Err(e) => {
            show_fatal_error(&format!("Failed to start async runtime:\n{e}"));
            std::process::exit(1);
        }
    };

    let media_base = match rt.block_on(media_server::start_media_server(paths.clone())) {
        Ok(server) => server.base_url(),
        Err(e) => {
            show_fatal_error(&format!("Failed to start local media server:\n{e:#}"));
            std::process::exit(1);
        }
    };

    // Keep runtime alive in background for the local media server
    std::thread::spawn(move || {
        rt.block_on(std::future::pending::<()>());
    });

    spawn_codec_backfill(paths.db_file.clone(), config.ffmpeg_path.clone());

    let (ui_tx, ui_rx) = std::sync::mpsc::channel::<DaemonUiEvent>();
    let recorder = match RecorderHandle::start(paths.clone(), config, Some(ui_tx.clone())) {
        Ok(r) => Arc::new(r),
        Err(e) => {
            show_fatal_error(&format!("Failed to start LumaClip capture engine:\n{e:#}"));
            std::process::exit(1);
        }
    };

    let shutting_down = Arc::new(AtomicBool::new(false));
    catalogue_copy::spawn(&paths);
    commands::library::spawn_housekeeping(&paths);
    sessions::spawn(Arc::clone(&recorder), &paths, Arc::clone(&shutting_down));
    let tray_recorder = Arc::clone(&recorder);
    let tray_shutting_down = Arc::clone(&shutting_down);
    let ui_channel = Mutex::new(Some((ui_tx, ui_rx)));

    let app_builder = tauri::Builder::default()
        .manage(StudioState {
            paths,
            media_base,
            recorder: Arc::clone(&recorder),
            db: Arc::new(Mutex::new(db)),
            last_reconcile_ms: Arc::new(AtomicU64::new(0)),
            active_export_cancel: Mutex::new(None),
            active_upload_abort: tokio::sync::Mutex::new(None),
            jobs: Arc::default(),
            open_clip: Mutex::new(None),
        })
        .setup(move |app| {
            let (ui_tx, ui_rx) = ui_channel
                .lock()
                .ok()
                .and_then(|mut s| s.take())
                .ok_or_else(|| anyhow::anyhow!("UI event receiver already consumed"))?;
            tray::spawn_tray_thread(
                app.handle().clone(),
                Arc::clone(&tray_recorder),
                ui_tx,
                ui_rx,
                Arc::clone(&tray_shutting_down),
            )?;
            spawn_ui_stall_watchdog(
                app.handle().clone(),
                Arc::clone(&tray_recorder),
                Arc::clone(&tray_shutting_down),
            );
            if !minimized {
                main_window::open_or_focus(app.handle());
            }
            Ok(())
        })
        .on_window_event(main_window::on_event)
        .invoke_handler(tauri::generate_handler![
            autostart::get_autostart_enabled,
            autostart::set_autostart_enabled,
            commands::recorder::get_media_base_url,
            commands::recorder::get_daemon_telemetry,
            commands::recorder::daemon_save_replay,
            commands::recorder::daemon_set_paused,
            commands::recorder::take_picture,
            commands::recorder::daemon_drop_marker,
            commands::recorder::daemon_toggle_manual_record,
            commands::recorder::daemon_set_replay_enabled,
            commands::recorder::ignore_game_exe,
            commands::recorder::capture_test_clip,
            commands::recorder::set_hotkeys_suspended,
            commands::recorder::get_unsaved_recordings,
            commands::recorder::open_unsaved_recordings_folder,
            commands::recorder::retry_unsaved_recordings,
            commands::settings::get_config,
            commands::settings::update_config,
            commands::settings::get_system_hardware,
            commands::settings::list_audio_input_devices,
            commands::settings::pick_clips_folder,
            commands::settings::pick_folder,
            commands::settings::list_running_programs,
            commands::settings::pick_program,
            commands::settings::pick_ffmpeg_binary,
            commands::settings::check_ffmpeg_status,
            commands::settings::mark_onboarding_completed,
            commands::settings::remember_export_choices,
            commands::settings::resolve_program_path,
            commands::settings::export_diagnostics_zip,
            commands::clips::list_clips,
            commands::clips::reconcile_library,
            commands::clips::star_clip,
            commands::clips::rename_clip,
            commands::clips::delete_clip,
            commands::clips::remove_offline_clips,
            commands::clips::get_offline_state,
            commands::clips::get_storage_stats,
            commands::clips::prune_unstarred,
            commands::clips::open_clips_folder,
            commands::clips::open_exports_folder,
            commands::editor::prepare_clip_editor,
            commands::editor::prepare_editor_audio,
            commands::editor::prepare_editor_filmstrip,
            commands::editor::prepare_filmstrip_part,
            commands::editor::generate_hdr_preview_proxy,
            commands::editor::grab_still_frame,
            commands::editor::default_tonemap_params,
            commands::exports::export_clip,
            commands::exports::save_trimmed_clip,
            commands::exports::overwrite_original_clip,
            commands::exports::shrink_clip,
            commands::exports::cancel_active_job,
            commands::exports::preview_discord_fit_plan,
            commands::exports::copy_exported_file_to_clipboard,
            commands::exports::supports_av1_export,
            commands::exports::open_youtube_studio,
            commands::exports::reveal_exported_file,
            commands::discord::save_discord_webhook,
            commands::discord::delete_discord_webhook,
            commands::discord::share_to_discord_webhook,
            commands::editor::plan_discord_lengths,
            commands::editor::render_friend_still,
            commands::jobs::start_job,
            commands::jobs::list_jobs,
            commands::jobs::cancel_job,
            commands::jobs::retry_job,
            commands::jobs::dismiss_job,
            commands::library::get_clip,
            commands::library::set_clips_starred,
            commands::library::set_clip_moment,
            commands::library::mark_clips_reviewed,
            commands::library::save_clip_edit,
            commands::library::set_open_clip,
            commands::library::delete_clips,
            commands::library::undo_delete,
            commands::library::get_storage_outlook,
            commands::extras::list_play_sessions,
            commands::extras::start_drag_out,
            commands::extras::copy_clip_files,
            commands::extras::find_lost_clips,
            commands::extras::add_lost_clips,
            commands::extras::list_catalogue_copies,
            commands::extras::restore_catalogue_copy,
            commands::shell::get_autostart,
            commands::shell::get_version_info,
            commands::shell::open_download_page,
            commands::shell::play_sound,
            commands::shell::library_visible,
            commands::shell::list_monitors,
            commands::shell::get_recorder_report,
            commands::shell::play_last_seconds,
            commands::shell::pause_until_next_game,
            commands::shell::restart_recorder,
        ]);

    let app = match app_builder.build(tauri::generate_context!()) {
        Ok(a) => a,
        Err(e) => {
            recorder.shutdown();
            show_fatal_error(&format!("LumaClip failed to initialize UI:\n{e:#}"));
            std::process::exit(1);
        }
    };

    let exit_recorder = Arc::clone(&recorder);
    let exit_flag = Arc::clone(&shutting_down);
    app.run(move |_app_handle, event| match event {
        tauri::RunEvent::ExitRequested { api, .. } => {
            if !exit_flag.load(Ordering::Acquire) {
                // Closing the Studio window destroys WebView2 (0 MB UI RAM) while tray + engine stay alive.
                api.prevent_exit();
            }
        }
        tauri::RunEvent::Exit => {
            exit_recorder.shutdown();
            sessions::finish();
        }
        _ => {}
    });
}
#[cfg(test)]
mod tests;
