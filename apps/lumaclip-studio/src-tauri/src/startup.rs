//! What happens before there is a window: one instance only, the log, the crash record, the messages that need no window.

use crate::*;
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUERY_USER_NOTIFICATION_STATE, QUNS_BUSY, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{MB_SETFOREGROUND, MB_TOPMOST};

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

/// Tells the user what happened to the settings or to the list of clips. Recording does not
/// wait until somebody has read it. The box comes in front of every other window, so while
/// a game is played a balloon says it, and the box follows when the game is over.
pub(crate) fn show_notes(notes: Vec<String>, recorder: Arc<RecorderHandle>, shutting_down: Arc<AtomicBool>) {
    if notes.is_empty() {
        return;
    }
    let work = move || {
        let text = notes.join("\n\n");
        let has_to_wait = || {
            let playing = recorder.telemetry_snapshot().active_game.is_some();
            would_disturb(playing, unsafe { SHQueryUserNotificationState() }.unwrap_or_default())
        };
        if has_to_wait() {
            tray::balloon("LumaClip", &text);
        }
        while has_to_wait() {
            std::thread::sleep(std::time::Duration::from_secs(5));
            if shutting_down.load(Ordering::Relaxed) {
                return;
            }
        }
        show_warning(&text);
    };
    if let Err(e) = std::thread::Builder::new().name("lumaclip-notes".into()).spawn(work) {
        tracing::warn!("The notes could not be shown: {e}");
    }
}

/// Whether a box would push itself in front of a game, or of whatever else has the whole
/// screen.
fn would_disturb(playing: bool, screen: QUERY_USER_NOTIFICATION_STATE) -> bool {
    playing || matches!(screen, QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE)
}

fn show_warning(msg: &str) {
    let wide_msg: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(wide_msg.as_ptr()),
            w!("LumaClip"),
            MB_OK | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST,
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
                        // The one that runs opens or shows its window itself. Only the
                        // program the user has just started may put a window in front, so
                        // it passes that on.
                        let _ = AllowSetForegroundWindow(ASFW_ANY);
                        let wm_show = RegisterWindowMessageW(tray::WAKE_STUDIO_MSG_NAME);
                        if wm_show != 0 {
                            let _ =
                                PostMessageW(HWND_BROADCAST, wm_show, WPARAM(0), LPARAM(0));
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
/// is no longer in the catalog - auto-cleanup and files deleted in Explorer left them behind -
/// and in the others what was made of an earlier file of the clip.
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
        .filter(|e| {
            let id = e.file_name().to_string_lossy().into_owned();
            if known_ids.contains(&id) {
                return sweep_earlier_versions(&e.path(), &id, catalog);
            }
            std::fs::remove_dir_all(e.path()).is_ok()
        })
        .count()
}

/// Version 1 put what it made straight into the clip's folder: that belongs to no file any
/// more. Whether anything went.
fn sweep_earlier_versions(folder: &Path, clip_id: &str, catalog: &ClipCatalog) -> bool {
    // This list first: what is made of a new recording meanwhile is not on it.
    let mut there: Vec<_> = std::fs::read_dir(folder).into_iter().flatten().flatten().collect();
    let Ok(Some(clip)) = catalog.get_clip(clip_id) else {
        // Undo can still bring it back.
        return false;
    };
    // The picture of "What friends see" is made again for every look.
    let listed = commands::editor::listed_version_of(&clip);
    there.retain(|e| !e.file_name().to_string_lossy().starts_with("friend.") && e.file_name() != listed.as_str());
    // Mostly nothing is left. Only otherwise the recording itself is asked: its drive can take
    // long to answer, and this is done for every clip that was ever open in the editor.
    if there.is_empty() {
        return false;
    }
    let version = commands::editor::version_of(&clip);
    let mut went = false;
    for old in there.into_iter().filter(|e| e.file_name() != version.as_str()) {
        let path = old.path();
        let gone = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        went |= gone.is_ok();
    }
    went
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
                            "MAIN_THREAD_STALL elapsed_ms={} state={:?} in_game={}",
                            elapsed_ms,
                            tel.state,
                            tel.active_game.is_some()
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

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::{QUNS_ACCEPTS_NOTIFICATIONS, QUNS_QUIET_TIME};

    #[test]
    fn a_note_does_not_push_itself_in_front_of_a_game() {
        assert!(would_disturb(true, QUNS_ACCEPTS_NOTIFICATIONS), "a game in a window");
        for whole_screen in [QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_PRESENTATION_MODE] {
            assert!(would_disturb(false, whole_screen), "a game the recorder has not found yet");
        }
        // The last one: Windows gave no answer.
        for free in [QUNS_ACCEPTS_NOTIFICATIONS, QUNS_QUIET_TIME, Default::default()] {
            assert!(!would_disturb(false, free));
        }
    }
}
