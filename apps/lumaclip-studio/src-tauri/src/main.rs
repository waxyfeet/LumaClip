#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(all(not(debug_assertions), dev))]
compile_error!("Release builds must enable Tauri `custom-protocol` feature so frontend assets are embedded instead of loading localhost:1420.");

mod diagnostics;
mod media_server;
mod tray;

use lumaclip_audio::{list_input_devices, AudioDeviceInfo};
use lumaclip_capture::{probe_system_hardware, HardwareCapabilities};
use lumaclip_core::{
    chrono, is_safe_id, resolve_storage_layout, unreachable_clips, AppConfig, AudioTrackMeta,
    ClipCatalog, ClipCodec,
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
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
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
    FindWindowW, MessageBoxW, PostMessageW, RegisterWindowMessageW, SetForegroundWindow, ShowWindow,
    HWND_BROADCAST, MB_ICONERROR, MB_ICONWARNING, MB_OK, SW_RESTORE, SW_SHOWNORMAL,
};

struct StudioState {
    paths: LumaClipPaths,
    /// `http://127.0.0.1:<port>/<token>` of the local media server.
    media_base: String,
    recorder: Arc<RecorderHandle>,
    db: Arc<Mutex<ClipCatalog>>,
    last_reconcile_ms: Arc<AtomicU64>,
    active_export_cancel: Mutex<Option<Arc<AtomicBool>>>,
    active_upload_abort: tokio::sync::Mutex<Option<tokio::task::AbortHandle>>,
}

struct OwnedMutexHandle(HANDLE);

impl Drop for OwnedMutexHandle {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct PreparedEditorBundle {
    clip: ClipRecord,
    video_url: String,
    proxy_url: Option<String>,
    audio_tracks: Vec<PreparedAudioLane>,
    audio_ready: bool,
    filmstrip_urls: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct PreparedAudioLane {
    track_index: u8,
    name: String,
    audio_url: String,
    peaks: Vec<f32>,
}

#[derive(Debug, Clone, Serialize)]
struct FfmpegStatus {
    found: bool,
    path: Option<String>,
    version: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct StorageStats {
    unstarred_bytes: u64,
    cap_gb: u32,
}

/// Which clips cannot be reached right now, and whether new clips have somewhere to go.
/// Asked for apart from the clip list: finding out means asking Windows about drives and
/// shares, which can take seconds when one is offline, and the list must not wait for it.
#[derive(Debug, Clone, Serialize)]
struct OfflineState {
    /// Clip id to the place its file is in, for the clips that cannot be reached.
    clips: std::collections::HashMap<String, UnreachablePlace>,
    /// The drive new clips are saved to, when it is not connected right now.
    clips_drive_offline: Option<String>,
}

/// What deleting a clip from the Library did. The interface says which of its two
/// questions the user answered (`keep_file`), and the answer is carried out only as given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum DeleteClipOutcome {
    /// The entry and the video file are gone.
    Deleted,
    /// The entry is gone; the file was left in a place that cannot be reached.
    EntryRemoved { place: UnreachablePlace },
    /// Nothing was changed: the clip can be reached again.
    PlaceIsBack,
    /// Nothing was changed: the clip's place cannot be reached, so its file cannot be deleted.
    PlaceIsAway { place: UnreachablePlace },
    /// The clip was no longer in the Library.
    NotFound,
}

impl From<ConfirmedDelete> for DeleteClipOutcome {
    fn from(done: ConfirmedDelete) -> Self {
        match done {
            ConfirmedDelete::Deleted => Self::Deleted,
            ConfirmedDelete::EntryRemoved(place) => Self::EntryRemoved { place },
            ConfirmedDelete::PlaceIsBack => Self::PlaceIsBack,
            ConfirmedDelete::PlaceIsAway(place) => Self::PlaceIsAway { place },
            ConfirmedDelete::NotFound => Self::NotFound,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct StudioExportPayload {
    clip_id: String,
    start_ms: u64,
    end_ms: u64,
    tracks: Vec<TrackMixSetting>,
    mode: ExportMode,
    normalize_loudness: bool,
    delete_original: bool,
    output_filename: Option<String>,
    #[serde(default)]
    edits: EditOptions,
    /// The Export tab's quality, codec, size and frame-rate choices for an SDR export.
    #[serde(default)]
    output: Option<OutputOptions>,
}

#[derive(Debug, Clone, Deserialize)]
struct SaveTrimmedPayload {
    clip_id: String,
    start_ms: u64,
    end_ms: u64,
    tracks: Vec<TrackMixSetting>,
    #[serde(default)]
    edits: EditOptions,
    tonemap: ToneMapParams,
    keep_hdr: bool,
}

fn show_warning(msg: &str) {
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

fn show_fatal_error(msg: &str) {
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

fn acquire_single_instance_mutex(wake_existing: bool) -> Option<OwnedMutexHandle> {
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

fn open_url_shell(url: &str) -> anyhow::Result<()> {
    let wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let res = ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
        if (res.0 as isize) <= 32 {
            anyhow::bail!("ShellExecuteW failed with code {}", res.0 as isize);
        }
    }
    Ok(())
}

fn validate_safe_id(id: &str, label: &str) -> Result<(), String> {
    if !is_safe_id(id) {
        return Err(format!("Invalid {label}"));
    }
    Ok(())
}

fn validate_output_filename(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 160 {
        return Err("Invalid output filename".into());
    }
    let p = Path::new(trimmed);
    let mut comps = p.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => return Err("Output filename must not contain path separators".into()),
    }
    if !trimmed.to_ascii_lowercase().ends_with(".mp4") {
        return Err("Output filename must end with .mp4".into());
    }
    Ok(trimmed.to_string())
}

fn validate_allowed_file_path(
    file_path: &str,
    clip: Option<&ClipRecord>,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
) -> Result<PathBuf, String> {
    let raw = Path::new(file_path);
    let canonical = std::fs::canonicalize(raw)
        .map_err(|e| format!("File path does not exist ({file_path}): {e}"))?;
    if !canonical.is_file() {
        return Err("Target path is not a file".into());
    }

    let mut allowed_roots: Vec<PathBuf> = Vec::new();
    for base in [&cfg.buffer.clips_dir, &paths.default_clips_dir] {
        // Only the LumaClip folders inside the configured location: the location itself can
        // be a whole drive ("F:\\") and must not make every file on it shareable.
        let layout = resolve_storage_layout(base);
        for sub in [&layout.root, &layout.clips_dir, &layout.exports_dir] {
            if let Ok(p) = std::fs::canonicalize(sub) {
                allowed_roots.push(p);
            }
        }
    }
    if let Some(c) = clip {
        if let Some(parent) = c.file_path.parent() {
            if let Ok(p) = std::fs::canonicalize(parent) {
                allowed_roots.push(p);
            }
        }
    }

    if allowed_roots.iter().any(|root| canonical.starts_with(root)) {
        Ok(canonical)
    } else {
        Err("Access denied: file path is outside allowed LumaClip clips folders".into())
    }
}

/// Releases the export-cancel slot only if it still belongs to this job. A job that was
/// cancelled and finishes late must not wipe the flag of the job that replaced it.
fn release_export_slot(state: &StudioState, own_flag: &Arc<AtomicBool>) {
    if let Ok(mut active) = state.active_export_cancel.lock() {
        if active.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, own_flag)) {
            *active = None;
        }
    }
}

/// `dir\name.mp4`, or `dir\name (2).mp4`, `(3)`... when that file already exists, so a second
/// export of the same clip never silently replaces the first.
fn unique_export_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let as_path = Path::new(file_name);
    let stem = as_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_name.to_string());
    let ext = as_path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (2..10_000u32)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap_or(candidate)
}

/// Removes per-clip editor cache folders (audio previews, filmstrip, proxy video) whose clip
/// is no longer in the catalog - auto-cleanup and files deleted in Explorer left them behind.
fn sweep_orphan_previews(previews_dir: &Path, catalog: &ClipCatalog) -> usize {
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

fn load_config_for(paths: &LumaClipPaths) -> Result<AppConfig, String> {
    AppConfig::load_or_create(&paths.config_file, paths.default_clips_dir.clone())
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
fn get_media_base_url(state: State<'_, StudioState>) -> String {
    state.media_base.clone()
}

#[tauri::command]
async fn get_daemon_telemetry(state: State<'_, StudioState>) -> Result<DaemonTelemetry, String> {
    let rec = Arc::clone(&state.recorder);
    Ok(rec.telemetry_snapshot())
}

#[tauri::command]
async fn daemon_save_replay(
    state: State<'_, StudioState>,
    duration_secs: Option<u32>,
) -> Result<String, String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.save_replay_blocking(duration_secs))
        .await
        .map_err(|e| e.to_string())?
        .map(|(clip_id, _)| clip_id)
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn daemon_set_paused(state: State<'_, StudioState>, paused: bool) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.set_paused(paused).map_err(|e| format!("{e:#}")))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn daemon_drop_marker(state: State<'_, StudioState>, label: Option<String>) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.drop_marker(label).map_err(|e| format!("{e:#}")))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn daemon_toggle_manual_record(state: State<'_, StudioState>) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.toggle_manual_record().map_err(|e| format!("{e:#}")))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn daemon_set_replay_enabled(state: State<'_, StudioState>, enabled: bool) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.set_replay_enabled(enabled).map_err(|e| format!("{e:#}")))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn ignore_game_exe(state: State<'_, StudioState>, exe_name: String) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.ignore_game_exe(exe_name).map_err(|e| format!("{e:#}")))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn capture_test_clip(state: State<'_, StudioState>) -> Result<String, String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || rec.capture_test_clip_blocking(4))
        .await
        .map_err(|e| e.to_string())?
        .map(|(clip_id, _)| clip_id)
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn get_config(state: State<'_, StudioState>) -> Result<AppConfig, String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || load_config_for(&paths))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn update_config(state: State<'_, StudioState>, config: AppConfig) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    let autostart = config.start_with_windows;
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        rec.update_config(config).map_err(|e| format!("{e:#}"))?;
        let _ = set_autostart_registry(autostart);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Remembers that the first-run wizard was seen, without touching any other setting (a
/// whole-config write from the wizard's close button would also rewrite autostart).
#[tauri::command]
async fn mark_onboarding_completed(state: State<'_, StudioState>) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || {
        rec.mark_onboarding_completed()
            .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Keeps the Export tab's choices for the next time the editor opens, without touching any
/// other setting. Returns what was written.
#[tauri::command]
async fn remember_export_choices(
    state: State<'_, StudioState>,
    choices: OutputOptions,
) -> Result<OutputOptions, String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || {
        rec.remember_export_choices(choices)
            .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Releases / restores the global hotkeys while Settings is capturing a new combination.
#[tauri::command]
fn set_hotkeys_suspended(state: State<'_, StudioState>, suspended: bool) {
    state.recorder.set_hotkeys_suspended(suspended);
}

#[tauri::command]
async fn list_clips(
    app: AppHandle,
    state: State<'_, StudioState>,
    query: ClipQuery,
) -> Result<Vec<ClipRecord>, String> {
    let db_arc = Arc::clone(&state.db);
    let last_reconcile = Arc::clone(&state.last_reconcile_ms);
    let db_file = state.paths.db_file.clone();
    tokio::task::spawn_blocking(move || -> Result<Vec<ClipRecord>, String> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let prev = last_reconcile.load(Ordering::Relaxed);
        if now_ms.saturating_sub(prev) >= 60_000
            && last_reconcile
                .compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            std::thread::Builder::new()
                .name("lumaclip-reconcile".into())
                .spawn(move || {
                    if let Ok(cat) = ClipCatalog::open(&db_file) {
                        if let Ok(removed) = cat.reconcile_missing_files() {
                            if removed > 0 {
                                let _ = app.emit("library-reconciled", removed);
                            }
                        }
                    }
                })
                .ok();
        }

        let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.list_clips(&query).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Which clips of the Library cannot be reached right now (see [`OfflineState`]).
#[tauri::command]
async fn get_offline_state(state: State<'_, StudioState>) -> Result<OfflineState, String> {
    let paths = state.paths.clone();
    let db_arc = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || -> Result<OfflineState, String> {
        let files = {
            let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
            db.clip_files().map_err(|e| format!("{e:#}"))?
        };
        // Outside the lock: nothing else has to wait while Windows is asked about drives.
        let clips = unreachable_clips(&files);
        // A clips folder that does not exist yet on a drive that is there is not a
        // problem: saving creates it. Settings that cannot be read are not this command's
        // to report.
        let clips_drive_offline = load_config_for(&paths).ok().and_then(|cfg| {
            ClipCatalog::offline_drive(&resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir)
        });
        Ok(OfflineState {
            clips,
            clips_drive_offline,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn reconcile_library(
    state: State<'_, StudioState>,
    force: Option<bool>,
) -> Result<usize, String> {
    let force_now = force.unwrap_or(false);
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let prev = state.last_reconcile_ms.load(Ordering::Relaxed);
    if !force_now && now_ms.saturating_sub(prev) < 2_000 {
        return Ok(0);
    }
    if !force_now
        && state
            .last_reconcile_ms
            .compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return Ok(0);
    }
    if force_now {
        state.last_reconcile_ms.store(now_ms, Ordering::Relaxed);
    }

    let db_file = state.paths.db_file.clone();
    let previews_dir = state.paths.previews_dir.clone();
    tokio::task::spawn_blocking(move || -> Result<usize, String> {
        let cat = ClipCatalog::open(&db_file).map_err(|e| format!("{e:#}"))?;
        let removed = cat.reconcile_missing_files().map_err(|e| format!("{e:#}"))?;
        let swept = sweep_orphan_previews(&previews_dir, &cat);
        if swept > 0 {
            tracing::info!("Removed {swept} orphaned editor cache folder(s)");
        }
        Ok(removed)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn star_clip(state: State<'_, StudioState>, clip_id: String, starred: bool) -> Result<(), String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let db_arc = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.set_starred(&clip_id, starred).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn rename_clip(state: State<'_, StudioState>, clip_id: String, title: String) -> Result<(), String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let trimmed = title.trim().to_string();
    if trimmed.is_empty() {
        return Err("Clip title cannot be empty".into());
    }
    let db_arc = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.rename_clip(&clip_id, &trimmed).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Deletes a clip as the user confirmed it. `keep_file` says which question they were
/// asked: `true` for "remove from the Library; the file stays where it is" (a clip that
/// could not be reached), absent or `false` for "delete the file". On that first path no
/// video file is ever deleted, whatever has changed since the question was put.
#[tauri::command]
async fn delete_clip(
    state: State<'_, StudioState>,
    clip_id: String,
    keep_file: Option<bool>,
) -> Result<DeleteClipOutcome, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let db_arc = Arc::clone(&state.db);
    let preview_dir = state.paths.previews_dir.join(&clip_id);
    tokio::task::spawn_blocking(move || -> Result<DeleteClipOutcome, String> {
        let outcome: DeleteClipOutcome = {
            let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
            db.delete_clip_as_confirmed(&clip_id, keep_file.unwrap_or(false))
                .map_err(|e| format!("{e:#}"))?
                .into()
        };
        // The editor's cache goes with the entry, and only with it.
        if matches!(
            outcome,
            DeleteClipOutcome::Deleted
                | DeleteClipOutcome::EntryRemoved { .. }
                | DeleteClipOutcome::NotFound
        ) {
            let _ = std::fs::remove_dir_all(preview_dir);
        }
        Ok(outcome)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Removes from the Library the clips in `clip_ids` that still cannot be reached, and says
/// how many went. `clip_ids` are the clips the user was shown and confirmed. Only entries
/// (and LumaClip's own thumbnails and editor caches) go: no video file is touched.
#[tauri::command]
async fn remove_offline_clips(
    state: State<'_, StudioState>,
    clip_ids: Vec<String>,
) -> Result<usize, String> {
    for id in &clip_ids {
        validate_safe_id(id, "clip_id")?;
    }
    let db_arc = Arc::clone(&state.db);
    let previews_dir = state.paths.previews_dir.clone();
    tokio::task::spawn_blocking(move || -> Result<usize, String> {
        let removed = {
            let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
            db.remove_unreachable_entries(&clip_ids)
                .map_err(|e| format!("{e:#}"))?
        };
        for id in &removed {
            let _ = std::fs::remove_dir_all(previews_dir.join(id));
        }
        Ok(removed.len())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_storage_stats(state: State<'_, StudioState>) -> Result<StorageStats, String> {
    let paths = state.paths.clone();
    let db_arc = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || -> Result<StorageStats, String> {
        let cfg = load_config_for(&paths)?;
        let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        let unstarred_bytes = db.unstarred_storage_bytes().map_err(|e| format!("{e:#}"))?;
        Ok(StorageStats {
            unstarred_bytes,
            cap_gb: cfg.buffer.max_unstarred_storage_gb,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn prune_unstarred(state: State<'_, StudioState>) -> Result<usize, String> {
    let paths = state.paths.clone();
    let db_arc = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || -> Result<usize, String> {
        let cfg = load_config_for(&paths)?;
        let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.prune_unstarred_to_cap(cfg.buffer.max_unstarred_storage_gb)
            .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// How many audio lanes the editor shows for `clip`. The Library knows that for the clips
/// it has track details of. Without them (a row from an early version, or a clip saved
/// with every lane muted, which has no audio at all) the file is asked. The editor used to
/// assume exactly one lane: it then tried, on every opening, to extract audio that a clip
/// without sound does not have, and showed only the first lane of an old clip with
/// several. `ffmpeg_override` is only asked for when the file has to be looked at.
/// Unknown (ffprobe missing or failing) stays one.
fn editor_track_count(
    clip: &ClipRecord,
    ffmpeg_override: impl FnOnce() -> Option<PathBuf>,
) -> usize {
    if !clip.tracks.is_empty() {
        return clip.tracks.len();
    }
    resolve_ffmpeg_binary(ffmpeg_override().as_deref())
        .ok()
        .and_then(|ffmpeg| count_audio_streams(&ffmpeg, &clip.file_path))
        .unwrap_or(1)
}

/// Corrects the codec label of Library entries from earlier versions, in the background,
/// a little after start ([`ClipCatalog::backfill_exact_codecs`]). The label is shown in
/// the editor's header, which reads it when a clip is opened. One short ffprobe run per
/// clip, at below-normal priority, once: about a minute and a half for a thousand clips.
fn spawn_codec_backfill(db_file: PathBuf, ffmpeg_override: Option<PathBuf>) {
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

fn build_audio_lanes_from_previews(
    clip: &ClipRecord,
    media_base: &str,
    extracted: Vec<AudioTrackPreview>,
) -> Vec<PreparedAudioLane> {
    extracted
        .into_iter()
        .map(|t| {
            let name = clip
                .tracks
                .get(t.track_index as usize)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| format!("Track {}", t.track_index + 1));
            PreparedAudioLane {
                track_index: t.track_index,
                name,
                audio_url: format!(
                    "{media_base}/audio/{}/{}?v={}",
                    clip.id, t.track_index, clip.file_size_bytes
                ),
                peaks: t.peaks,
            }
        })
        .collect()
}

#[tauri::command]
async fn prepare_clip_editor(
    state: State<'_, StudioState>,
    clip_id: String,
) -> Result<PreparedEditorBundle, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let paths = state.paths.clone();
    let media_base = state.media_base.clone();
    let db_arc = Arc::clone(&state.db);

    tokio::task::spawn_blocking(move || -> Result<PreparedEditorBundle, String> {
        let clip = {
            let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
            db.get_clip(&clip_id)
                .map_err(|e| format!("{e:#}"))?
                .ok_or_else(|| format!("Clip {clip_id} not found"))?
        };

        if !clip.file_path.is_file() {
            // A drive that is not connected is not a deleted clip: say which, so the next
            // step (plug it back in) is obvious.
            return Err(match ClipCatalog::unreachable_location(&clip.file_path) {
                Some(UnreachablePlace { place, is_drive: true }) => format!(
                    "this clip is on {place}, which is not connected right now. Reconnect it and try again."
                ),
                Some(UnreachablePlace { place, is_drive: false }) => format!(
                    "this clip's folder was not found: {place}. It may have been moved, renamed or deleted."
                ),
                None => format!(
                    "Clip video file is missing from disk: {}",
                    clip.file_path.display()
                ),
            });
        }

        let cache_dir = paths.previews_dir.join(&clip.id);
        let proxy_path = cache_dir.join("proxy.mp4");
        let proxy_url = proxy_path.is_file().then(|| {
            format!(
                "{media_base}/proxy/{}?v={}",
                clip.id, clip.file_size_bytes
            )
        });
        let video_url = format!(
            "{media_base}/video/{}?v={}",
            clip.id, clip.file_size_bytes
        );

        let track_count = editor_track_count(&clip, || {
            load_config_for(&paths).ok().and_then(|cfg| cfg.ffmpeg_path)
        });
        let (audio_tracks, audio_ready) =
            if track_count == 0 {
                // No audio in the file: no lane to show and nothing to prepare.
                (Vec::new(), true)
            } else if let Some(cached) =
                try_load_cached_audio_tracks_and_peaks(&cache_dir, track_count)
            {
                (build_audio_lanes_from_previews(&clip, &media_base, cached), true)
            } else {
                let stubs = if clip.tracks.is_empty() {
                    (0..track_count)
                        .map(|idx| PreparedAudioLane {
                            track_index: idx as u8,
                            // The name `build_audio_lanes_from_previews` gives it too.
                            name: format!("Track {}", idx + 1),
                            audio_url: String::new(),
                            peaks: Vec::new(),
                        })
                        .collect()
                } else {
                    clip.tracks
                        .iter()
                        .map(|t| PreparedAudioLane {
                            track_index: t.index,
                            name: t.name.clone(),
                            audio_url: String::new(),
                            peaks: Vec::new(),
                        })
                        .collect()
                };
                (stubs, false)
            };

        let filmstrip_urls = try_load_cached_filmstrip_frames(&cache_dir, 12)
            .map(|frames| {
                (0..frames.len())
                    .map(|idx| {
                        format!(
                            "{media_base}/filmstrip/{}/{}?v={}",
                            clip.id, idx, clip.file_size_bytes
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(PreparedEditorBundle {
            clip,
            video_url,
            proxy_url,
            audio_tracks,
            audio_ready,
            filmstrip_urls,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn prepare_editor_audio(
    state: State<'_, StudioState>,
    clip_id: String,
) -> Result<Vec<PreparedAudioLane>, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let paths = state.paths.clone();
    let media_base = state.media_base.clone();
    let cfg = load_config_for(&paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&clip_id)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| format!("Clip {clip_id} not found"))?
    };

    tokio::task::spawn_blocking(move || -> Result<Vec<PreparedAudioLane>, String> {
        let cache_dir = paths.previews_dir.join(&clip.id);
        let track_count = editor_track_count(&clip, || cfg.ffmpeg_path.clone());
        if track_count == 0 {
            return Ok(Vec::new());
        }
        let extracted = extract_audio_tracks_and_peaks(
            &clip.file_path,
            &cache_dir,
            track_count,
            cfg.ffmpeg_path.as_deref(),
        )
        .map_err(|e| format!("Audio demux failed: {e:#}"))?;
        Ok(build_audio_lanes_from_previews(&clip, &media_base, extracted))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn prepare_editor_filmstrip(
    state: State<'_, StudioState>,
    clip_id: String,
) -> Result<Vec<String>, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let paths = state.paths.clone();
    let media_base = state.media_base.clone();
    let cfg = load_config_for(&paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&clip_id)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| format!("Clip {clip_id} not found"))?
    };

    tokio::task::spawn_blocking(move || -> Result<Vec<String>, String> {
        let cache_dir = paths.previews_dir.join(&clip.id);
        let frames = generate_filmstrip_frames(
            &clip.file_path,
            &cache_dir,
            clip.duration_ms,
            clip.is_hdr,
            clip.hdr_stats.max_cll,
            12,
            cfg.ffmpeg_path.as_deref(),
        )
        .map_err(|e| format!("Filmstrip generation failed: {e:#}"))?;
        Ok((0..frames.len())
            .map(|idx| {
                format!(
                    "{media_base}/filmstrip/{}/{}?v={}",
                    clip.id, idx, clip.file_size_bytes
                )
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn generate_hdr_preview_proxy(
    state: State<'_, StudioState>,
    clip_id: String,
) -> Result<String, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let paths = state.paths.clone();
    let media_base = state.media_base.clone();
    let cfg = load_config_for(&paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&clip_id)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| format!("Clip {clip_id} not found"))?
    };

    tokio::task::spawn_blocking(move || -> Result<String, String> {
        let proxy_path = paths.previews_dir.join(&clip.id).join("proxy.mp4");
        generate_preview_proxy(
            &clip.file_path,
            &proxy_path,
            clip.is_hdr,
            clip.hdr_stats.max_cll,
            cfg.ffmpeg_path.as_deref(),
        )
        .map_err(|e| format!("Preview proxy failed: {e:#}"))?;
        Ok(format!(
            "{media_base}/proxy/{}?v={}",
            clip.id, clip.file_size_bytes
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Catalog metadata for the audio streams written by an export that keeps lanes separate
/// (`preserve_audio_tracks`): one stream per unmuted lane, in mixer order, re-indexed from 0.
fn library_audio_tracks(src: &[AudioTrackMeta], mix: &[TrackMixSetting]) -> Vec<AudioTrackMeta> {
    mix.iter()
        .filter(|t| !t.muted && t.gain > 0.001)
        .enumerate()
        .map(|(out_idx, t)| AudioTrackMeta {
            index: out_idx as u8,
            name: src
                .iter()
                .find(|s| s.index == t.track_index)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| format!("Audio {}", out_idx + 1)),
            sample_rate: 48_000,
            channels: 2,
        })
        .collect()
}

/// Moves highlight markers onto the timeline of an exported file, dropping the ones whose
/// moment was trimmed or snipped out.
fn remap_markers(markers: &[HighlightMarker], exp: &ExportResult) -> Vec<HighlightMarker> {
    markers
        .iter()
        .filter_map(|m| {
            exp.map_source_ms(m.timestamp_ms).map(|ts| HighlightMarker {
                timestamp_ms: ts.min(exp.duration_ms),
                ..m.clone()
            })
        })
        .collect()
}

/// Same as [`remap_markers`] for the 1 Hz HDR luminance timeline.
fn remap_nit_timeline(samples: &[PerSecondNitSample], exp: &ExportResult) -> Vec<PerSecondNitSample> {
    let mut out: Vec<PerSecondNitSample> = Vec::with_capacity(samples.len());
    for s in samples {
        let Some(ms) = exp.map_source_ms(s.sec_offset as u64 * 1000) else {
            continue;
        };
        let sec = ((ms + 500) / 1000) as u32;
        if out.last().is_some_and(|prev| prev.sec_offset >= sec) {
            continue;
        }
        out.push(PerSecondNitSample { sec_offset: sec, ..*s });
    }
    out
}

/// Codec the catalog should record for a Library clip produced by `run_export`: the one
/// of the encoder that wrote the file. For a stream copy, or an encoder this build does
/// not know, the written file is asked (`probed`: FFmpeg's name for its video codec),
/// because the source's label can be wrong for a clip from an earlier version, and a
/// label written here is never corrected later. Only if that fails: what the source says.
fn exported_library_codec(
    src: ClipCodec,
    exp: &ExportResult,
    probed: impl FnOnce() -> Option<String>,
) -> ClipCodec {
    match exp.video_encoder.as_deref() {
        Some("av1_nvenc") => ClipCodec::Av110Bit,
        Some("hevc_nvenc") => ClipCodec::Hevc10Bit,
        Some("h264_nvenc") => ClipCodec::H264,
        _ => probed()
            .and_then(|name| ClipCodec::from_ffmpeg_name(&name))
            .unwrap_or(src),
    }
}

/// FFmpeg's name for the video codec of `file`, for [`exported_library_codec`].
fn probed_codec_name(file: &Path, ffmpeg_override: Option<&Path>) -> Option<String> {
    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override).ok()?;
    probe_video_codec_name(&ffmpeg, file)
}

#[tauri::command]
async fn export_clip(
    app: AppHandle,
    state: State<'_, StudioState>,
    payload: StudioExportPayload,
) -> Result<ExportResult, String> {
    validate_safe_id(&payload.clip_id, "clip_id")?;
    let safe_override_name = payload
        .output_filename
        .as_deref()
        .map(validate_output_filename)
        .transpose()?;

    let paths = state.paths.clone();
    let cfg = load_config_for(&paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&payload.clip_id)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| "Clip not found".to_string())?
    };

    if payload.delete_original && clip.starred {
        // Starring is the app's protection against deletion everywhere else.
        return Err(
            "This clip is starred, so it will not be deleted after export. Unstar it first, or untick \"Delete Raw Replay After Export\"."
                .into(),
        );
    }

    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let mut active = state
            .active_export_cancel
            .lock()
            .map_err(|_| "Export cancel lock poisoned".to_string())?;
        if let Some(prev) = active.replace(Arc::clone(&cancel_flag)) {
            prev.store(true, Ordering::Relaxed);
        }
    }

    let cancel_for_blocking = Arc::clone(&cancel_flag);
    let clip_for_blocking = clip.clone();
    let paths_for_blocking = paths.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<ExportResult, String> {
        let out_dir = resolve_storage_layout(&cfg.buffer.clips_dir).exports_dir;
        let _ = std::fs::create_dir_all(&out_dir);
        let suffix: std::borrow::Cow<'static, str> = match &payload.mode {
            ExportMode::LosslessHdr => std::borrow::Cow::Borrowed("trimmed_hdr"),
            ExportMode::GpuToneMapSdr { .. } => std::borrow::Cow::Borrowed("sdr"),
            ExportMode::DiscordAutoFit { limit_mb, .. } => {
                std::borrow::Cow::Owned(format!("discord_{limit_mb}mb"))
            }
        };
        let output_path = match safe_override_name {
            Some(name) => out_dir.join(name),
            None => {
                let stem = clip_for_blocking
                    .file_path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| clip_for_blocking.id.clone());
                unique_export_path(&out_dir, &format!("{stem}_{suffix}.mp4"))
            }
        };

        let req = ExportRequest {
            input_path: clip_for_blocking.file_path.clone(),
            output_path,
            start_ms: payload.start_ms,
            end_ms: payload.end_ms,
            src_width: clip_for_blocking.width,
            src_height: clip_for_blocking.height,
            src_fps: clip_for_blocking.fps,
            src_is_hdr: clip_for_blocking.is_hdr,
            src_max_cll: clip_for_blocking.hdr_stats.max_cll,
            tracks: payload.tracks,
            mode: payload.mode,
            normalize_loudness: payload.normalize_loudness,
            ffmpeg_override: cfg.ffmpeg_path.clone(),
            edits: payload.edits,
            supports_av1_hw: cached_supports_av1_hw(),
            preserve_audio_tracks: false,
            output: payload.output,
            src_video: None,
        };

        let result = run_export_cancellable(&req, &cancel_for_blocking, |p| {
            let _ = app.emit("export-progress", p);
        })
        .map_err(|e| format!("{e:#}"))?;
        if let Some(notice) = result.tonemap_fallback_notice() {
            let _ = app.emit("export-notice", notice);
        }

        // After a CPU tone-map fallback the export does not look like what the user was
        // shown. The original is their only way to redo it, so it is kept.
        if payload.delete_original && !result.tonemap_cpu_fallback {
            delete_original_after_trim(&clip_for_blocking.file_path)
                .map_err(|e| format!("Failed to delete original clip file: {e:#}"))?;
            if let Some(ref thumb) = clip_for_blocking.thumbnail_path {
                if thumb.exists() {
                    let _ = std::fs::remove_file(thumb);
                }
            }
            let _ =
                std::fs::remove_dir_all(paths_for_blocking.previews_dir.join(&clip_for_blocking.id));
        }

        Ok(result)
    })
    .await
    .map_err(|e| e.to_string())?;

    release_export_slot(&state, &cancel_flag);

    let export_res = result?;
    if payload.delete_original && !export_res.tonemap_cpu_fallback {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.delete_clip(&clip.id, false)
            .map_err(|e| format!("Failed to remove original clip from catalog: {e:#}"))?;
    }

    Ok(export_res)
}

#[tauri::command]
async fn save_trimmed_clip(
    app: AppHandle,
    state: State<'_, StudioState>,
    payload: SaveTrimmedPayload,
) -> Result<ClipRecord, String> {
    validate_safe_id(&payload.clip_id, "clip_id")?;
    let paths = state.paths.clone();
    let cfg = load_config_for(&paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&payload.clip_id)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| "Clip not found".to_string())?
    };

    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let mut active = state
            .active_export_cancel
            .lock()
            .map_err(|_| "Export cancel lock poisoned".to_string())?;
        if let Some(prev) = active.replace(Arc::clone(&cancel_flag)) {
            prev.store(true, Ordering::Relaxed);
        }
    }

    let kept_segments =
        compute_kept_segments_ms(payload.start_ms, payload.end_ms, &payload.edits.cut_ranges);
    if kept_segments.is_empty() {
        return Err("All footage inside the selection was snipped out".into());
    }
    let (out_w, out_h) = payload
        .edits
        .crop
        .as_ref()
        .and_then(|c| compute_crop_rect(clip.width, clip.height, c))
        .map(|(w, h, _, _)| (w, h))
        .unwrap_or((clip.width, clip.height));

    let new_id = Uuid::new_v4().to_string();
    let short_id = &new_id[..8];
    let clips_dir = resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir;
    let _ = std::fs::create_dir_all(&clips_dir);
    let stem = clip
        .file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| clip.id.clone());
    let output_path = clips_dir.join(format!("{stem}_trim_{short_id}.mp4"));

    let out_is_hdr = clip.is_hdr && payload.keep_hdr;
    let mode = if !clip.is_hdr || payload.keep_hdr {
        ExportMode::LosslessHdr
    } else {
        ExportMode::GpuToneMapSdr {
            tonemap: payload.tonemap,
            use_av1: false,
        }
    };

    // A Library clip keeps its lanes separate so the mixer still works when it is reopened.
    let new_tracks = library_audio_tracks(&clip.tracks, &payload.tracks);
    let req = ExportRequest {
        input_path: clip.file_path.clone(),
        output_path: output_path.clone(),
        start_ms: payload.start_ms,
        end_ms: payload.end_ms,
        src_width: clip.width,
        src_height: clip.height,
        src_fps: clip.fps,
        src_is_hdr: clip.is_hdr,
        src_max_cll: clip.hdr_stats.max_cll,
        tracks: payload.tracks,
        mode,
        // The lanes are kept as they are: loudness normalisation belongs to exports.
        normalize_loudness: false,
        ffmpeg_override: cfg.ffmpeg_path.clone(),
        edits: payload.edits,
        supports_av1_hw: cached_supports_av1_hw(),
        preserve_audio_tracks: true,
        // A clip that stays in the Library is not given the Export tab's choices.
        output: None,
        src_video: None,
    };

    let cancel_for_blocking = Arc::clone(&cancel_flag);
    let thumb_path = paths.thumbnails_dir.join(format!("{new_id}.webp"));
    let ffmpeg_override = cfg.ffmpeg_path.clone();
    let max_cll = clip.hdr_stats.max_cll;
    let res = tokio::task::spawn_blocking(move || -> Result<(ExportResult, bool), String> {
        let exp = run_export_cancellable(&req, &cancel_for_blocking, |p| {
            let _ = app.emit("export-progress", p);
        })
        .map_err(|e| format!("{e:#}"))?;
        if let Some(notice) = exp.tonemap_fallback_notice() {
            let _ = app.emit("export-notice", notice);
        }
        let thumb_ok = generate_tonemapped_thumbnail(
            &exp.output_path,
            &thumb_path,
            exp.duration_ms,
            out_is_hdr,
            max_cll,
            ffmpeg_override.as_deref(),
        )
        .is_ok();
        Ok((exp, thumb_ok))
    })
    .await
    .map_err(|e| e.to_string())?;

    release_export_slot(&state, &cancel_flag);

    let (exp, thumb_ok) = res?;
    let new_markers = remap_markers(&clip.markers, &exp);
    let new_nit_timeline = if out_is_hdr {
        remap_nit_timeline(&clip.nit_timeline, &exp)
    } else {
        Vec::new()
    };
    let new_codec = exported_library_codec(clip.codec, &exp, || {
        probed_codec_name(&exp.output_path, cfg.ffmpeg_path.as_deref())
    });

    let new_clip = ClipRecord {
        id: new_id.clone(),
        title: format!("{} (Trim)", clip.title),
        game_name: clip.game_name.clone(),
        game_exe: clip.game_exe.clone(),
        file_path: exp.output_path,
        thumbnail_path: thumb_ok.then(|| paths.thumbnails_dir.join(format!("{new_id}.webp"))),
        created_at: chrono::Utc::now(),
        // The real duration of the written file: a stream-copied trim starts on a keyframe and
        // can be longer than the selection.
        duration_ms: exp.duration_ms,
        width: out_w,
        height: out_h,
        fps: clip.fps,
        codec: new_codec,
        is_hdr: out_is_hdr,
        hdr_stats: clip.hdr_stats,
        mastering_display: if out_is_hdr {
            clip.mastering_display
        } else {
            None
        },
        file_size_bytes: exp.file_size_bytes,
        starred: clip.starred,
        tracks: new_tracks,
        markers: new_markers,
        nit_timeline: new_nit_timeline,
        uploads: Vec::new(),
    };

    let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
    db.insert_clip(&new_clip).map_err(|e| format!("{e:#}"))?;
    Ok(new_clip)
}

#[tauri::command]
async fn overwrite_original_clip(
    app: AppHandle,
    state: State<'_, StudioState>,
    payload: SaveTrimmedPayload,
) -> Result<ClipRecord, String> {
    validate_safe_id(&payload.clip_id, "clip_id")?;
    let paths = state.paths.clone();
    let cfg = load_config_for(&paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&payload.clip_id)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| "Clip not found".to_string())?
    };

    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let mut active = state
            .active_export_cancel
            .lock()
            .map_err(|_| "Export cancel lock poisoned".to_string())?;
        if let Some(prev) = active.replace(Arc::clone(&cancel_flag)) {
            prev.store(true, Ordering::Relaxed);
        }
    }

    let kept_segments =
        compute_kept_segments_ms(payload.start_ms, payload.end_ms, &payload.edits.cut_ranges);
    if kept_segments.is_empty() {
        return Err("All footage inside the selection was snipped out".into());
    }
    let (out_w, out_h) = payload
        .edits
        .crop
        .as_ref()
        .and_then(|c| compute_crop_rect(clip.width, clip.height, c))
        .map(|(w, h, _, _)| (w, h))
        .unwrap_or((clip.width, clip.height));

    let parent_dir = clip.file_path.parent().unwrap_or(&cfg.buffer.clips_dir);
    let tmp_dest = parent_dir.join(format!(".overwrite_{}.mp4", Uuid::new_v4().simple()));

    // Overwriting replaces the only copy of the recording, so it never degrades it: the HDR
    // master stays HDR (the Export tab's "Keep HDR" toggle and loudness normalisation are
    // export-only choices and are deliberately ignored here) and unmuted lanes stay separate.
    let out_is_hdr = clip.is_hdr;
    let mode = ExportMode::LosslessHdr;
    let new_tracks = library_audio_tracks(&clip.tracks, &payload.tracks);
    let req = ExportRequest {
        input_path: clip.file_path.clone(),
        output_path: tmp_dest.clone(),
        start_ms: payload.start_ms,
        end_ms: payload.end_ms,
        src_width: clip.width,
        src_height: clip.height,
        src_fps: clip.fps,
        src_is_hdr: clip.is_hdr,
        src_max_cll: clip.hdr_stats.max_cll,
        tracks: payload.tracks,
        mode,
        normalize_loudness: false,
        ffmpeg_override: cfg.ffmpeg_path.clone(),
        edits: payload.edits,
        supports_av1_hw: cached_supports_av1_hw(),
        preserve_audio_tracks: true,
        // A clip that stays in the Library is not given the Export tab's choices.
        output: None,
        src_video: None,
    };

    let cancel_for_blocking = Arc::clone(&cancel_flag);
    let orig_path = clip.file_path.clone();
    let preview_dir = paths.previews_dir.join(&clip.id);
    let thumb_path = paths.thumbnails_dir.join(format!("{}.webp", clip.id));
    let ffmpeg_override = cfg.ffmpeg_path.clone();
    let max_cll = clip.hdr_stats.max_cll;

    let res = tokio::task::spawn_blocking(move || -> Result<(ExportResult, bool), String> {
        let exp = run_export_cancellable(&req, &cancel_for_blocking, |p| {
            let _ = app.emit("export-progress", p);
        })
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp_dest);
            format!("{e:#}")
        })?;

        // Never delete the original before the replacement is in place: swap with rollback so
        // a locked file or a failed move leaves the recording exactly as it was.
        replace_file_with_rollback(&tmp_dest, &orig_path).map_err(|e| {
            if orig_path.exists() {
                let _ = std::fs::remove_file(&tmp_dest);
                format!(
                    "Could not replace the original clip, so it was left unchanged (close any external player that has it open): {e:#}"
                )
            } else {
                // Extremely unlikely double failure: the original is parked next to its old
                // location (see the error text). Keep the new file too; delete nothing.
                format!(
                    "Could not finish replacing the original clip: {e:#}. The edited version is at {}.",
                    tmp_dest.display()
                )
            }
        })?;

        let _ = std::fs::remove_dir_all(&preview_dir);
        let thumb_ok = generate_tonemapped_thumbnail(
            &orig_path,
            &thumb_path,
            exp.duration_ms,
            out_is_hdr,
            max_cll,
            ffmpeg_override.as_deref(),
        )
        .is_ok();

        Ok((exp, thumb_ok))
    })
    .await
    .map_err(|e| e.to_string())?;

    release_export_slot(&state, &cancel_flag);

    let (exp, thumb_ok) = res?;
    let new_markers = remap_markers(&clip.markers, &exp);
    let new_nit_timeline = remap_nit_timeline(&clip.nit_timeline, &exp);
    let new_codec = exported_library_codec(clip.codec, &exp, || {
        probed_codec_name(&clip.file_path, cfg.ffmpeg_path.as_deref())
    });
    let final_thumb = thumb_ok.then(|| paths.thumbnails_dir.join(format!("{}.webp", clip.id)));

    let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
    db.update_clip_after_overwrite(
        &clip.id,
        &ClipOverwriteUpdate {
            duration_ms: exp.duration_ms,
            width: out_w,
            height: out_h,
            codec: new_codec,
            is_hdr: out_is_hdr,
            file_size_bytes: exp.file_size_bytes,
            tracks: &new_tracks,
            markers: &new_markers,
            nit_timeline: &new_nit_timeline,
            thumbnail_path: final_thumb.as_deref(),
        },
    )
    .map_err(|e| format!("{e:#}"))?;
    let updated = db
        .get_clip(&clip.id)
        .map_err(|e| format!("{e:#}"))?
        .ok_or_else(|| "Clip disappeared after overwrite".to_string())?;
    Ok(updated)
}

/// What [`shrink_clip`] did.
#[derive(Debug, Clone, Serialize)]
struct ShrinkClipOutcome {
    clip: ClipRecord,
    /// `false`: the recording was left exactly as it was; `note` says why.
    shrunk: bool,
    note: Option<String>,
    before_bytes: u64,
    after_bytes: u64,
}

/// The catalogue's codec for a file written by `encoder`.
fn library_codec_of_encoder(encoder: &str, fallback: ClipCodec) -> ClipCodec {
    match encoder {
        "av1_nvenc" => ClipCodec::Av110Bit,
        "hevc_nvenc" => ClipCodec::Hevc10Bit,
        "h264_nvenc" => ClipCodec::H264,
        _ => fallback,
    }
}

/// Replaces a recording with a more compressed copy of itself: the whole clip, same length,
/// picture size, frame times, HDR and sound streams. Edits open in the editor play no part.
/// The recording is only replaced once the copy has been checked against it, and is left
/// alone when the copy would not be meaningfully smaller.
#[tauri::command]
async fn shrink_clip(
    app: AppHandle,
    state: State<'_, StudioState>,
    clip_id: String,
    strength: ShrinkStrength,
) -> Result<ShrinkClipOutcome, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let paths = state.paths.clone();
    let cfg = load_config_for(&paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&clip_id)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| "Clip not found".to_string())?
    };
    let parent_dir = clip.file_path.parent().unwrap_or(&cfg.buffer.clips_dir);
    let tmp_dest = parent_dir.join(format!(".shrink_{}.mp4", Uuid::new_v4().simple()));
    let req = ShrinkRequest {
        input_path: clip.file_path.clone(),
        output_path: tmp_dest.clone(),
        strength,
        src_is_hdr: clip.is_hdr,
        src_fps: clip.fps,
        supports_av1_hw: cached_supports_av1_hw(),
        ffmpeg_override: cfg.ffmpeg_path.clone(),
    };

    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let mut active = state
            .active_export_cancel
            .lock()
            .map_err(|_| "Export cancel lock poisoned".to_string())?;
        if let Some(prev) = active.replace(Arc::clone(&cancel_flag)) {
            prev.store(true, Ordering::Relaxed);
        }
    }

    let cancel_for_blocking = Arc::clone(&cancel_flag);
    let orig_path = clip.file_path.clone();
    let preview_dir = paths.previews_dir.join(&clip.id);
    let res = tokio::task::spawn_blocking(move || {
        let shrunk = run_shrink_cancellable(&req, &cancel_for_blocking, |p| {
            let _ = app.emit("export-progress", p);
        })
        .map_err(|e| format!("{e:#}"))?;
        if !shrunk.written {
            return Ok(shrunk);
        }
        // Last chance to back out: from here on the recording is replaced.
        if cancel_for_blocking.load(Ordering::Relaxed) {
            let _ = std::fs::remove_file(&tmp_dest);
            return Err("Export cancelled".to_string());
        }
        // Never delete the recording before its replacement is in place: swap with rollback,
        // so a locked file or a failed move leaves it exactly as it was.
        replace_file_with_rollback(&tmp_dest, &orig_path).map_err(|e| {
            if orig_path.exists() {
                let _ = std::fs::remove_file(&tmp_dest);
                format!(
                    "Could not replace the recording, so it was left unchanged (close any external player that has it open): {e:#}"
                )
            } else {
                // Extremely unlikely double failure: the recording is parked next to its old
                // location (see the error text). Keep the new file too; delete nothing.
                format!(
                    "Could not finish replacing the recording: {e:#}. The shrunk copy is at {}.",
                    tmp_dest.display()
                )
            }
        })?;
        // Previews were made from the file as it was; they are made again when needed.
        let _ = std::fs::remove_dir_all(&preview_dir);
        Ok::<_, String>(shrunk)
    })
    .await
    .map_err(|e| e.to_string());

    release_export_slot(&state, &cancel_flag);
    let shrunk = res??;

    if !shrunk.written {
        return Ok(ShrinkClipOutcome {
            before_bytes: shrunk.source_bytes,
            after_bytes: shrunk.source_bytes,
            shrunk: false,
            note: shrunk.note,
            clip,
        });
    }
    let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
    // Only the size and the codec changed: the rest of the row (length, markers, brightness
    // timeline, thumbnail) is not written, so nothing saved to it meanwhile is undone.
    db.update_clip_after_shrink(
        &clip.id,
        shrunk.file_size_bytes,
        library_codec_of_encoder(&shrunk.video_encoder, clip.codec),
    )
    .map_err(|e| {
        format!("The recording was shrunk, but the Library could not be updated and still shows its old size: {e:#}")
    })?;
    let updated = db
        .get_clip(&clip.id)
        .map_err(|e| format!("{e:#}"))?
        .ok_or_else(|| "Clip disappeared after shrinking".to_string())?;
    Ok(ShrinkClipOutcome {
        clip: updated,
        shrunk: true,
        note: shrunk.note,
        before_bytes: shrunk.source_bytes,
        after_bytes: shrunk.file_size_bytes,
    })
}

#[tauri::command]
async fn grab_still_frame(
    state: State<'_, StudioState>,
    clip_id: String,
    timestamp_ms: u64,
    tonemap: ToneMapParams,
    crop: Option<CropSettings>,
) -> Result<(), String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let cfg = load_config_for(&state.paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&clip_id)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| "Clip not found".to_string())?
    };

    let crop_filter = crop
        .as_ref()
        .and_then(|c| compute_crop_rect(clip.width, clip.height, c))
        .map(|(w, h, x, y)| format!("crop={w}:{h}:{x}:{y}"));

    tokio::task::spawn_blocking(move || {
        grab_still_frame_to_clipboard(
            &clip.file_path,
            timestamp_ms,
            clip.is_hdr,
            clip.hdr_stats.max_cll,
            &tonemap,
            crop_filter.as_deref(),
            cfg.ffmpeg_path.as_deref(),
        )
        .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn cancel_active_job(state: State<'_, StudioState>) -> Result<(), String> {
    if let Ok(mut active_export) = state.active_export_cancel.lock() {
        if let Some(flag) = active_export.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }
    let mut active_upload = state.active_upload_abort.lock().await;
    if let Some(handle) = active_upload.take() {
        handle.abort();
    }
    Ok(())
}

#[tauri::command]
async fn preview_discord_fit_plan(
    state: State<'_, StudioState>,
    clip_id: String,
    start_ms: u64,
    end_ms: u64,
    limit_mb: u32,
    use_av1: bool,
    edits: Option<EditOptions>,
) -> Result<DiscordFitPlan, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let db_arc = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || -> Result<DiscordFitPlan, String> {
        let clip = {
            let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
            db.get_clip(&clip_id)
                .map_err(|e| format!("{e:#}"))?
                .ok_or_else(|| "Clip not found".to_string())?
        };
        let ed = edits.unwrap_or_default();
        let kept = compute_kept_segments_ms(start_ms, end_ms, &ed.cut_ranges);
        let kept_ms: u64 = if kept.is_empty() {
            end_ms.saturating_sub(start_ms)
        } else {
            kept.iter().map(|&(s, e)| e - s).sum()
        };
        let speed = ed.speed.clamp(0.5, 2.0) as f64;
        let duration_secs = ((kept_ms as f64 / 1000.0) / speed).max(0.5);
        let (eff_w, eff_h) = ed
            .crop
            .as_ref()
            .and_then(|c| compute_crop_rect(clip.width, clip.height, c))
            .map(|(w, h, _, _)| (w, h))
            .unwrap_or((clip.width, clip.height));

        Ok(compute_discord_fit_plan(
            limit_mb,
            duration_secs,
            eff_w,
            eff_h,
            clip.fps,
            use_av1 && cached_supports_av1_hw(),
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn copy_exported_file_to_clipboard(
    state: State<'_, StudioState>,
    file_path: String,
) -> Result<(), String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let cfg = load_config_for(&paths)?;
        let validated = validate_allowed_file_path(&file_path, None, &cfg, &paths)?;
        copy_file_to_clipboard(&validated).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_discord_webhook(
    state: State<'_, StudioState>,
    name: String,
    webhook_url: String,
) -> Result<DiscordWebhookTarget, String> {
    let webhook_url = webhook_url.trim().to_string();
    validate_discord_webhook_url(&webhook_url).map_err(|e| format!("{e:#}"))?;
    let mut cfg = load_config_for(&state.paths)?;
    let id = Uuid::new_v4().to_string();
    save_secret(&format!("discord_webhook_{id}"), &webhook_url).map_err(|e| format!("{e:#}"))?;
    let target = DiscordWebhookTarget {
        id,
        name: name.trim().to_string(),
        has_secret: true,
    };
    cfg.upload.discord_webhooks.push(target.clone());
    if let Err(e) = state.recorder.update_config(cfg) {
        let _ = delete_secret(&format!("discord_webhook_{}", target.id));
        return Err(format!("{e:#}"));
    }
    Ok(target)
}

#[tauri::command]
async fn delete_discord_webhook(state: State<'_, StudioState>, id: String) -> Result<(), String> {
    validate_safe_id(&id, "webhook_id")?;
    let mut cfg = load_config_for(&state.paths)?;
    cfg.upload.discord_webhooks.retain(|w| w.id != id);
    let _ = delete_secret(&format!("discord_webhook_{id}"));
    state
        .recorder
        .update_config(cfg)
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn share_to_discord_webhook(
    state: State<'_, StudioState>,
    clip_id: String,
    webhook_id: String,
    file_path: String,
    caption: String,
) -> Result<String, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    validate_safe_id(&webhook_id, "webhook_id")?;
    let cfg = load_config_for(&state.paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&clip_id).map_err(|e| format!("{e:#}"))?
    };
    let validated_path =
        validate_allowed_file_path(&file_path, clip.as_ref(), &cfg, &state.paths)?;

    let url = load_secret(&format!("discord_webhook_{webhook_id}"))
        .map_err(|e| format!("{e:#}"))?
        .ok_or_else(|| "Webhook secret not found in Windows Credential Manager".to_string())?;
    // Run the upload as its own task so "Cancel" really stops it: posting a clip is exactly
    // the kind of action a user must be able to abort.
    let task = tokio::spawn(async move {
        upload_to_discord_webhook(&url, &validated_path, &caption).await
    });
    *state.active_upload_abort.lock().await = Some(task.abort_handle());
    let joined = task.await;
    *state.active_upload_abort.lock().await = None;
    let res = match joined {
        Ok(upload) => upload.map_err(|e| format!("{e:#}"))?,
        Err(join_err) if join_err.is_cancelled() => {
            return Err("Discord upload cancelled".into());
        }
        Err(join_err) => return Err(join_err.to_string()),
    };
    let link = res.attachment_url.unwrap_or(res.message_id);
    if let Ok(db) = state.db.lock() {
        let _ = db.add_upload_record(&clip_id, "discord", &link);
    }
    Ok(link)
}

#[tauri::command]
async fn get_system_hardware() -> Result<HardwareCapabilities, String> {
    tokio::task::spawn_blocking(probe_system_hardware)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn list_audio_input_devices() -> Result<Vec<AudioDeviceInfo>, String> {
    tokio::task::spawn_blocking(list_input_devices)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

async fn pick_native_path(pick_folder: bool, title: String) -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(move || -> Result<Option<String>, String> {
        unsafe {
            let com_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let should_uninit = com_hr.is_ok();
            let result = (|| -> Result<Option<String>, String> {
                let dialog: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
                        .map_err(|e| format!("Failed to open dialog: {e}"))?;
                let opts = dialog
                    .GetOptions()
                    .map_err(|e| format!("Failed to read dialog options: {e}"))?;
                let flags = if pick_folder {
                    opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST
                } else {
                    opts | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST
                };
                dialog
                    .SetOptions(flags)
                    .map_err(|e| format!("Failed to set dialog options: {e}"))?;
                let wide_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
                dialog
                    .SetTitle(PCWSTR(wide_title.as_ptr()))
                    .map_err(|e| format!("Failed to set dialog title: {e}"))?;

                match dialog.Show(None) {
                    Ok(()) => {
                        let item = dialog
                            .GetResult()
                            .map_err(|e| format!("Failed to get selected path: {e}"))?;
                        let pwstr = item
                            .GetDisplayName(SIGDN_FILESYSPATH)
                            .map_err(|e| format!("Failed to read selected path: {e}"))?;
                        let path = pwstr.to_string().map_err(|e| e.to_string())?;
                        CoTaskMemFree(Some(pwstr.0 as *const _));
                        Ok(Some(path))
                    }
                    Err(_) => Ok(None),
                }
            })();
            if should_uninit {
                CoUninitialize();
            }
            result
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn pick_clips_folder() -> Result<Option<String>, String> {
    pick_native_path(true, "Select LumaClip Clips Output Folder".into()).await
}

#[tauri::command]
async fn pick_folder(title: Option<String>) -> Result<Option<String>, String> {
    pick_native_path(true, title.unwrap_or_else(|| "Select Folder".into())).await
}

#[tauri::command]
async fn pick_ffmpeg_binary() -> Result<Option<String>, String> {
    pick_native_path(false, "Select ffmpeg.exe".into()).await
}

#[tauri::command]
async fn check_ffmpeg_status(
    state: State<'_, StudioState>,
    override_path: Option<String>,
) -> Result<FfmpegStatus, String> {
    let paths = state.paths.clone();
    let cfg_override = if override_path.is_some() {
        override_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    } else {
        load_config_for(&paths)
            .ok()
            .and_then(|c| c.ffmpeg_path)
    };
    tokio::task::spawn_blocking(move || {
        let (found, path, version) = probe_ffmpeg_status(cfg_override.as_deref());
        FfmpegStatus {
            found,
            path: path.map(|p| p.to_string_lossy().into_owned()),
            version,
        }
    })
    .await
    .map_err(|e| e.to_string())
}

const RUN_KEY_PATH: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE_NAME: PCWSTR = w!("LumaClip");
const LEGACY_RUN_VALUE_NAME: PCWSTR = w!("LumaClipDaemon");

#[tauri::command]
async fn get_autostart_enabled() -> Result<bool, String> {
    tokio::task::spawn_blocking(|| unsafe {
        let mut hkey = HKEY::default();
        let status = RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY_PATH, 0, KEY_READ, &mut hkey);
        if status.is_err() {
            return Ok(false);
        }
        let query = RegQueryValueExW(hkey, RUN_VALUE_NAME, None, None, None, None);
        let _ = RegCloseKey(hkey);
        Ok(query.is_ok())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn set_autostart_registry(enabled: bool) -> Result<(), String> {
    unsafe {
        if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("Failed to locate LumaClip executable: {e}"))?;
            let cmd = format!("\"{}\" --minimized", exe.display());
            let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let byte_len = wide.len() * 2;
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, byte_len);

            let mut hkey = HKEY::default();
            let res = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN_KEY_PATH,
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            );
            if let Err(e) = res.ok() {
                return Err(format!("Failed to open HKCU Run registry key: {e}"));
            }
            let set_res = RegSetValueExW(hkey, RUN_VALUE_NAME, 0, REG_SZ, Some(bytes));
            let _ = RegDeleteValueW(hkey, LEGACY_RUN_VALUE_NAME);
            let _ = RegCloseKey(hkey);
            set_res
                .ok()
                .map_err(|e| format!("Failed to write HKCU Run value: {e}"))?;
        } else {
            let mut hkey = HKEY::default();
            let res = RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY_PATH, 0, KEY_WRITE, &mut hkey);
            if res.is_ok() {
                let del_res = RegDeleteValueW(hkey, RUN_VALUE_NAME);
                let _ = RegDeleteValueW(hkey, LEGACY_RUN_VALUE_NAME);
                let _ = RegCloseKey(hkey);
                if del_res != ERROR_FILE_NOT_FOUND {
                    del_res
                        .ok()
                        .map_err(|e| format!("Failed to remove HKCU Run value: {e}"))?;
                }
            }
        }
        Ok(())
    }
}

#[tauri::command]
async fn set_autostart_enabled(enabled: bool) -> Result<(), String> {
    tokio::task::spawn_blocking(move || set_autostart_registry(enabled))
        .await
        .map_err(|e| e.to_string())?
}

/// Whether this GPU can encode AV1 (the editor hides the AV1 option otherwise).
#[tauri::command]
async fn supports_av1_export() -> Result<bool, String> {
    tokio::task::spawn_blocking(cached_supports_av1_hw)
        .await
        .map_err(|e| e.to_string())
}

fn cached_supports_av1_hw() -> bool {
    static AV1_HW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AV1_HW.get_or_init(|| {
        probe_system_hardware()
            .map(|hw| hw.supports_av1_10bit)
            .unwrap_or(false)
    })
}

#[tauri::command]
async fn open_clips_folder(state: State<'_, StudioState>) -> Result<(), String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let cfg = load_config_for(&paths)?;
        let layout = resolve_storage_layout(&cfg.buffer.clips_dir);
        let _ = std::fs::create_dir_all(&layout.clips_dir);
        let _ = std::fs::create_dir_all(&layout.exports_dir);
        let url = layout.root.to_string_lossy().into_owned();
        open_url_shell(&url).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn open_exports_folder(state: State<'_, StudioState>) -> Result<(), String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let cfg = load_config_for(&paths)?;
        let layout = resolve_storage_layout(&cfg.buffer.clips_dir);
        let _ = std::fs::create_dir_all(&layout.exports_dir);
        let url = layout.exports_dir.to_string_lossy().into_owned();
        open_url_shell(&url).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Recordings that could not be saved and were set aside (see the recorder's
/// `unsaved-recordings` folder), for the Storage tab in Settings.
#[derive(Debug, Clone, Serialize)]
struct UnsavedRecordingsInfo {
    count: usize,
    total_bytes: u64,
    folders: Vec<String>,
}

#[tauri::command]
async fn get_unsaved_recordings(state: State<'_, StudioState>) -> Result<UnsavedRecordingsInfo, String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || -> Result<UnsavedRecordingsInfo, String> {
        let cfg = load_config_for(&paths)?;
        let found = list_unsaved_recordings(&cfg, &paths);
        Ok(UnsavedRecordingsInfo {
            count: found.count,
            total_bytes: found.total_bytes,
            folders: found
                .folders
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn open_unsaved_recordings_folder(state: State<'_, StudioState>) -> Result<(), String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let cfg = load_config_for(&paths)?;
        let found = list_unsaved_recordings(&cfg, &paths);
        if found.folders.is_empty() {
            return Err("There are no unsaved recordings.".into());
        }
        // The folders come from the recorder's own layout, never from the caller.
        for folder in &found.folders {
            // The trailing separator makes it unmistakably a folder for the shell.
            let target = format!("{}\\", folder.to_string_lossy().trim_end_matches(['\\', '/']));
            open_url_shell(&target).map_err(|e| format!("{e:#}"))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Clone, Serialize)]
struct UnsavedRetryInfo {
    saved: usize,
    failed: usize,
    discarded: usize,
    last_error: Option<String>,
}

/// One more attempt at saving the set-aside recordings. Answers when all have been tried,
/// which can take minutes for long recordings.
#[tauri::command]
async fn retry_unsaved_recordings(state: State<'_, StudioState>) -> Result<UnsavedRetryInfo, String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || {
        let outcome = rec.retry_unsaved_recordings();
        UnsavedRetryInfo {
            saved: outcome.saved,
            failed: outcome.failed,
            discarded: outcome.discarded,
            last_error: outcome.last_error,
        }
    })
    .await
    .map_err(|e| e.to_string())
}

/// `\\?\C:\x` -> `C:\x` and `\\?\UNC\server\share\x` -> `\\server\share\x`: the form
/// Windows reports for a running program, which is what list entries are compared with.
fn strip_verbatim_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

/// What a program path typed into Settings should be stored as.
#[derive(Debug, PartialEq, Eq)]
enum TypedProgramPath {
    /// The real location of the file: drive substitutions, mapped drives, junctions, links
    /// and 8.3 short names resolved.
    Resolved(String),
    /// The drive or share is there but the file is not. Storing it would make an entry
    /// that silently never matches.
    Missing,
    /// It exists but is a folder.
    NotAFile,
    /// It could not be checked: no access, or the drive or share is not connected right now
    /// (an unplugged games drive, a NAS that is off, a mapped drive this session does not
    /// have). The path may well be right, so what was typed is kept.
    Unchecked,
}

fn resolve_typed_program_path(typed: &Path) -> TypedProgramPath {
    match std::fs::canonicalize(typed) {
        Ok(real) if real.is_dir() => TypedProgramPath::NotAFile,
        Ok(real) => TypedProgramPath::Resolved(strip_verbatim_prefix(&real.to_string_lossy())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // "Not found" is also what an absent drive or share answers.
            let root_is_there = typed.ancestors().last().is_some_and(Path::exists);
            if root_is_there {
                TypedProgramPath::Missing
            } else {
                TypedProgramPath::Unchecked
            }
        }
        Err(_) => TypedProgramPath::Unchecked,
    }
}

/// Turns a full program path typed into "Always Treat as a Game" into the path Windows will
/// report when that program runs. A list entry is compared with that reported path, so
/// `Z:\Games\x.exe` on a mapped or SUBST drive, a path through a junction or an 8.3 short
/// name would otherwise never match, without any sign of it.
#[derive(Debug, Clone, Serialize)]
struct ResolvedProgramPath {
    path: String,
    /// `false` when the file could not be looked at and `path` is what was typed.
    verified: bool,
}

#[tauri::command]
async fn resolve_program_path(path: String) -> Result<ResolvedProgramPath, String> {
    tokio::task::spawn_blocking(move || -> Result<ResolvedProgramPath, String> {
        let typed = Path::new(path.trim());
        if !typed.is_absolute() {
            return Err("Enter the full path of the program, or just its file name.".into());
        }
        match resolve_typed_program_path(typed) {
            TypedProgramPath::Resolved(real) => Ok(ResolvedProgramPath {
                path: real,
                verified: true,
            }),
            TypedProgramPath::Unchecked => Ok(ResolvedProgramPath {
                path: path.trim().to_string(),
                verified: false,
            }),
            TypedProgramPath::Missing => Err(format!(
                "No program was found at {}. Check the path, or enter just the file name (for example Game.exe) to match it in any folder.",
                typed.display()
            )),
            TypedProgramPath::NotAFile => Err(format!(
                "{} is a folder. Enter the path of the game's .exe file.",
                typed.display()
            )),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn open_youtube_studio() -> Result<(), String> {
    tokio::task::spawn_blocking(|| {
        open_url_shell("https://studio.youtube.com/channel/UC/videos/upload?d=ud")
            .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn reveal_exported_file(
    state: State<'_, StudioState>,
    path: String,
) -> Result<(), String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let cfg = load_config_for(&paths)?;
        let canonical = validate_allowed_file_path(&path, None, &cfg, &paths)?;
        let raw_str = canonical.to_string_lossy();
        let clean = if let Some(unc) = raw_str.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{unc}")
        } else if let Some(local) = raw_str.strip_prefix(r"\\?\") {
            local.to_string()
        } else {
            raw_str.into_owned()
        };
        let select_arg = format!("/select,\"{clean}\"");
        let wide_exe: Vec<u16> = "explorer.exe".encode_utf16().chain(std::iter::once(0)).collect();
        let wide_arg: Vec<u16> = select_arg.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let res = ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(wide_exe.as_ptr()),
                PCWSTR(wide_arg.as_ptr()),
                None,
                SW_SHOWNORMAL,
            );
            if (res.0 as isize) <= 32 {
                return Err(format!("explorer.exe failed with code {}", res.0 as isize));
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn default_tonemap_params() -> ToneMapParams {
    ToneMapParams::default()
}

#[tauri::command]
async fn export_diagnostics_zip(state: State<'_, StudioState>) -> Result<String, String> {
    let paths = state.paths.clone();
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || -> Result<String, String> {
        let cfg = load_config_for(&paths)?;
        let tel = rec.telemetry_snapshot();
        let zip_path = diagnostics::create_sanitized_diagnostics_zip(&paths, &cfg, &tel)
            .map_err(|e| format!("{e:#}"))?;
        let select_arg = format!("/select,\"{}\"", zip_path.display());
        let wide_exe: Vec<u16> = "explorer.exe".encode_utf16().chain(std::iter::once(0)).collect();
        let wide_arg: Vec<u16> = select_arg.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(wide_exe.as_ptr()),
                PCWSTR(wide_arg.as_ptr()),
                None,
                SW_SHOWNORMAL,
            );
        }
        Ok(zip_path.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn init_gui_file_logging(paths: &LumaClipPaths) {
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

fn install_panic_hook(log_file: PathBuf) {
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

fn spawn_ui_stall_watchdog(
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

    init_gui_file_logging(&paths);
    install_panic_hook(paths.data_dir.join("lumaclip.log"));
    tracing::info!("Starting LumaClip Studio GUI (log={})", paths.data_dir.join("lumaclip.log").display());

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

    let db = match ClipCatalog::open(&paths.db_file) {
        Ok(catalog) => catalog,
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
    let recorder = match RecorderHandle::start(paths.clone(), config, Some(ui_tx)) {
        Ok(r) => Arc::new(r),
        Err(e) => {
            show_fatal_error(&format!("Failed to start LumaClip capture engine:\n{e:#}"));
            std::process::exit(1);
        }
    };

    let shutting_down = Arc::new(AtomicBool::new(false));
    let tray_recorder = Arc::clone(&recorder);
    let tray_shutting_down = Arc::clone(&shutting_down);
    let ui_rx_slot = Mutex::new(Some(ui_rx));

    let app_builder = tauri::Builder::default()
        .manage(StudioState {
            paths,
            media_base,
            recorder: Arc::clone(&recorder),
            db: Arc::new(Mutex::new(db)),
            last_reconcile_ms: Arc::new(AtomicU64::new(0)),
            active_export_cancel: Mutex::new(None),
            active_upload_abort: tokio::sync::Mutex::new(None),
        })
        .setup(move |app| {
            let ui_rx = ui_rx_slot
                .lock()
                .ok()
                .and_then(|mut s| s.take())
                .ok_or_else(|| anyhow::anyhow!("UI event receiver already consumed"))?;
            tray::spawn_tray_thread(
                app.handle().clone(),
                Arc::clone(&tray_recorder),
                ui_rx,
                Arc::clone(&tray_shutting_down),
            )?;
            spawn_ui_stall_watchdog(
                app.handle().clone(),
                Arc::clone(&tray_recorder),
                Arc::clone(&tray_shutting_down),
            );
            if !minimized {
                tray::open_or_focus_main_window(app.handle());
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_media_base_url,
            get_daemon_telemetry,
            daemon_save_replay,
            daemon_set_paused,
            daemon_drop_marker,
            daemon_toggle_manual_record,
            daemon_set_replay_enabled,
            ignore_game_exe,
            capture_test_clip,
            get_config,
            update_config,
            list_clips,
            reconcile_library,
            star_clip,
            rename_clip,
            delete_clip,
            remove_offline_clips,
            get_offline_state,
            get_storage_stats,
            prune_unstarred,
            prepare_clip_editor,
            prepare_editor_audio,
            prepare_editor_filmstrip,
            generate_hdr_preview_proxy,
            export_clip,
            save_trimmed_clip,
            overwrite_original_clip,
            shrink_clip,
            grab_still_frame,
            cancel_active_job,
            preview_discord_fit_plan,
            copy_exported_file_to_clipboard,
            save_discord_webhook,
            delete_discord_webhook,
            share_to_discord_webhook,
            get_system_hardware,
            list_audio_input_devices,
            pick_clips_folder,
            pick_folder,
            pick_ffmpeg_binary,
            check_ffmpeg_status,
            get_autostart_enabled,
            mark_onboarding_completed,
            remember_export_choices,
            supports_av1_export,
            set_hotkeys_suspended,
            set_autostart_enabled,
            open_clips_folder,
            open_exports_folder,
            open_youtube_studio,
            reveal_exported_file,
            get_unsaved_recordings,
            open_unsaved_recordings_folder,
            retry_unsaved_recordings,
            resolve_program_path,
            default_tonemap_params,
            export_diagnostics_zip,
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
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The installer is a separate program and repeats these names.
    #[test]
    fn the_installer_asks_the_tray_window_to_quit_by_the_names_the_app_uses() {
        let app = include_str!("tray.rs");
        let installer = include_str!("../../../../crates/lumaclip-installer/src/main.rs");
        for (constant, value) in [
            ("TRAY_WINDOW_CLASS", "LumaClipUnifiedTrayWindow"),
            ("QUIT_MSG_NAME", "LumaClipQuit"),
            ("ACCEPTS_QUIT_PROP", "LumaClipAcceptsQuit"),
        ] {
            let app_line = format!("pub const {constant}: PCWSTR = w!(\"{value}\");");
            let installer_line = format!("const {constant}: PCWSTR = w!(\"{value}\");");
            assert!(app.contains(&app_line), "tray.rs: {app_line}");
            assert!(installer.contains(&installer_line), "installer: {installer_line}");
        }
    }

    /// The version is written in four files. They have to agree: the installer and the
    /// app show one of them, and the recorder decides by another whether this is a new
    /// version that should try the set-aside recordings again.
    #[test]
    fn every_version_file_names_the_same_version() {
        let app = env!("CARGO_PKG_VERSION"); // apps/lumaclip-studio/src-tauri/Cargo.toml
        let json_version = |text: &str| {
            serde_json::from_str::<serde_json::Value>(text).unwrap()["version"]
                .as_str()
                .map(str::to_string)
        };
        let tauri_conf = json_version(include_str!("../tauri.conf.json"));
        let package_json = json_version(include_str!("../../package.json"));
        // `version = "x"` in the `[workspace.package]` table of the root Cargo.toml, which
        // every crate of the workspace (the recorder among them) takes its version from.
        let workspace = include_str!("../../../../Cargo.toml")
            .lines()
            .skip_while(|line| line.trim() != "[workspace.package]")
            .skip(1)
            .take_while(|line| !line.trim_start().starts_with('['))
            .find_map(|line| {
                let (key, value) = line.split_once('=')?;
                (key.trim() == "version").then(|| value.trim().trim_matches('"').to_string())
            });
        assert_eq!(tauri_conf.as_deref(), Some(app), "apps/lumaclip-studio/src-tauri/tauri.conf.json");
        assert_eq!(package_json.as_deref(), Some(app), "apps/lumaclip-studio/package.json");
        assert_eq!(workspace.as_deref(), Some(app), "[workspace.package] in the root Cargo.toml");
    }

    #[test]
    fn a_library_clip_made_by_an_export_gets_the_codec_of_the_encoder_that_wrote_it() {
        let export = |encoder: Option<&str>| {
            let mut exp: ExportResult = serde_json::from_str(
                r#"{"output_path":"a.mp4","file_size_bytes":1,"copied_to_clipboard":false}"#,
            )
            .unwrap();
            exp.video_encoder = encoder.map(str::to_string);
            exp
        };
        let hevc = ClipCodec::Hevc10Bit;
        // An SDR export of an HEVC recording is an H.264 file, not HEVC.
        let not_asked = || -> Option<String> { panic!("the encoder is known: no probe") };
        assert_eq!(
            exported_library_codec(hevc, &export(Some("h264_nvenc")), not_asked),
            ClipCodec::H264
        );
        assert_eq!(
            exported_library_codec(hevc, &export(Some("av1_nvenc")), not_asked),
            ClipCodec::Av110Bit
        );
        assert_eq!(
            exported_library_codec(ClipCodec::Av110Bit, &export(Some("hevc_nvenc")), not_asked),
            ClipCodec::Hevc10Bit
        );
        // A stream copy, or nothing known about the encoder: what the written file is.
        // The source of an old H.264 export can be labelled HEVC.
        let file_is = |name: &'static str| move || Some(name.to_string());
        assert_eq!(
            exported_library_codec(hevc, &export(Some("copy")), file_is("h264")),
            ClipCodec::H264
        );
        assert_eq!(exported_library_codec(hevc, &export(None), file_is("av1")), ClipCodec::Av110Bit);
        // Only when the file cannot be asked, or holds something else: the source's label.
        assert_eq!(exported_library_codec(hevc, &export(Some("copy")), || None), hevc);
        assert_eq!(exported_library_codec(ClipCodec::H264, &export(None), file_is("vp9")), ClipCodec::H264);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lumaclip_host_{tag}_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_typed_program_path_is_canonicalised_and_a_typo_is_rejected() {
        assert_eq!(strip_verbatim_prefix(r"\\?\C:\Games\x.exe"), r"C:\Games\x.exe");
        assert_eq!(strip_verbatim_prefix(r"\\?\UNC\nas\share\x.exe"), r"\\nas\share\x.exe");
        assert_eq!(strip_verbatim_prefix(r"D:\x.exe"), r"D:\x.exe");

        let dir = temp_dir("typed_path");
        let real_dir = dir.join("Real Folder");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::write(real_dir.join("Game.exe"), b"MZ").unwrap();
        // The canonical long path, without the verbatim prefix (the temp folder itself may
        // be spelled with an 8.3 short name, as on CI runners). That this is also what
        // Windows reports for a running program was checked by hand for local, junction,
        // SUBST, UNC and mapped-drive launches; this test does not start a program.
        let reported = strip_verbatim_prefix(
            &std::fs::canonicalize(real_dir.join("Game.exe")).unwrap().to_string_lossy(),
        );
        assert!(!reported.starts_with(r"\\?\"));

        // Another spelling of the same file.
        let roundabout = real_dir.join("..").join("Real Folder").join("GAME.EXE");
        assert_eq!(
            resolve_typed_program_path(&roundabout),
            TypedProgramPath::Resolved(reported.clone())
        );

        // Through a junction (what a moved Steam library or a linked folder looks like).
        let link = dir.join("link");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&real_dir)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if made {
            assert_eq!(
                resolve_typed_program_path(&link.join("Game.exe")),
                TypedProgramPath::Resolved(reported)
            );
            let _ = std::fs::remove_dir(&link); // removes the junction, not its target
        }

        // A typo is reported, not stored as an entry that never matches.
        assert_eq!(
            resolve_typed_program_path(&real_dir.join("Gmae.exe")),
            TypedProgramPath::Missing
        );
        assert_eq!(resolve_typed_program_path(&real_dir), TypedProgramPath::NotAFile);

        // A drive that is not connected is not a typo: the path is kept as typed.
        if let Some(letter) = ('D'..='Z').rev().find(|l| !Path::new(&format!("{l}:\\")).exists()) {
            assert_eq!(
                resolve_typed_program_path(Path::new(&format!("{letter}:\\Games\\Foo\\foo.exe"))),
                TypedProgramPath::Unchecked
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_export_gets_a_new_name_instead_of_replacing_the_first() {
        let dir = temp_dir("export_name");
        let first = unique_export_path(&dir, "Halo_sdr.mp4");
        assert_eq!(first, dir.join("Halo_sdr.mp4"));
        std::fs::write(&first, b"1").unwrap();

        let second = unique_export_path(&dir, "Halo_sdr.mp4");
        assert_eq!(second, dir.join("Halo_sdr (2).mp4"));
        std::fs::write(&second, b"2").unwrap();
        assert_eq!(unique_export_path(&dir, "Halo_sdr.mp4"), dir.join("Halo_sdr (3).mp4"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_cache_sweep_only_removes_folders_of_clips_that_no_longer_exist() {
        let dir = temp_dir("previews");
        let catalog = ClipCatalog::open(&dir.join("catalog.db")).unwrap();
        let previews = dir.join("previews");
        for name in ["kept-clip", "deleted-clip"] {
            std::fs::create_dir_all(previews.join(name)).unwrap();
            std::fs::write(previews.join(name).join("track_0.m4a"), b"x").unwrap();
        }
        std::fs::write(previews.join("loose-file.txt"), b"x").unwrap();
        catalog
            .insert_clip(&ClipRecord {
                id: "kept-clip".into(),
                title: "Kept".into(),
                game_name: "Game".into(),
                game_exe: "game.exe".into(),
                file_path: dir.join("kept.mp4"),
                thumbnail_path: None,
                created_at: lumaclip_core::chrono::Utc::now(),
                duration_ms: 1_000,
                width: 1920,
                height: 1080,
                fps: 60,
                codec: ClipCodec::Hevc10Bit,
                is_hdr: false,
                hdr_stats: Default::default(),
                mastering_display: None,
                file_size_bytes: 1,
                starred: false,
                tracks: Vec::new(),
                markers: Vec::new(),
                nit_timeline: Vec::new(),
                uploads: Vec::new(),
            })
            .unwrap();

        assert_eq!(sweep_orphan_previews(&previews, &catalog), 1);
        assert!(previews.join("kept-clip").is_dir());
        assert!(!previews.join("deleted-clip").exists());
        assert!(previews.join("loose-file.txt").is_file(), "only folders are swept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The interface reads these two answers by field name.
    #[test]
    fn delete_outcomes_and_the_offline_state_have_the_shape_the_interface_reads() {
        let drive = UnreachablePlace {
            place: "F:\\".into(),
            is_drive: true,
        };
        let json = |o: DeleteClipOutcome| serde_json::to_value(o).unwrap();
        assert_eq!(json(ConfirmedDelete::Deleted.into()), serde_json::json!({ "result": "deleted" }));
        assert_eq!(
            json(ConfirmedDelete::EntryRemoved(drive.clone()).into()),
            serde_json::json!({ "result": "entry_removed", "place": { "place": "F:\\", "is_drive": true } })
        );
        assert_eq!(
            json(ConfirmedDelete::PlaceIsBack.into()),
            serde_json::json!({ "result": "place_is_back" })
        );
        assert_eq!(
            json(ConfirmedDelete::PlaceIsAway(drive.clone()).into()),
            serde_json::json!({ "result": "place_is_away", "place": { "place": "F:\\", "is_drive": true } })
        );
        assert_eq!(json(ConfirmedDelete::NotFound.into()), serde_json::json!({ "result": "not_found" }));

        let state = OfflineState {
            clips: [("clip-1".to_string(), drive)].into_iter().collect(),
            clips_drive_offline: Some("F:\\".into()),
        };
        assert_eq!(
            serde_json::to_value(state).unwrap(),
            serde_json::json!({
                "clips": { "clip-1": { "place": "F:\\", "is_drive": true } },
                "clips_drive_offline": "F:\\"
            })
        );
    }
}
