use anyhow::{anyhow, Context, Result};
use lumaclip_core::{DaemonTelemetry, RecorderState, SaveInProgress, TidyReceipt};
use lumaclip_daemon::{hotkeys, DaemonUiEvent, RecorderHandle};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, WebviewWindowBuilder};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, KillTimer, PostMessageW, PostQuitMessage, RegisterClassW, RemovePropW,
    SetPropW,
    RegisterWindowMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, TrackPopupMenu,
    TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, HICON, ICONINFO, MF_GRAYED, MF_SEPARATOR,
    MF_STRING, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WM_APP,
    WM_COMMAND, WM_CONTEXTMENU, WM_CREATE, WM_DESTROY, WM_ENDSESSION, WM_HOTKEY,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_QUERYENDSESSION, WM_RBUTTONUP, WM_TIMER,
    WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

const WM_APP_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_APP_UI_EVENT: u32 = WM_APP + 11;
const TRAY_ICON_UID: u32 = 1;
const IDT_TOOLTIP_REFRESH: usize = 1;
pub const WAKE_STUDIO_MSG_NAME: PCWSTR = w!("LumaClipShowStudio");

/// The installer and uninstaller find the tray window by its class, see from the
/// property that this version understands the request, and post the registered message.
/// LumaClip then quits as it does for "Quit" in the tray menu: capture stops, a
/// recording in progress is written, running saves finish. (They used to end the process
/// after 0.9 s.) The three names are repeated in the installer; a test compares them.
///
/// The window and its property stay until that is done, so an installer started while
/// LumaClip is already quitting still finds it and waits.
pub const TRAY_WINDOW_CLASS: PCWSTR = w!("LumaClipUnifiedTrayWindow");
pub const QUIT_MSG_NAME: PCWSTR = w!("LumaClipQuit");
pub const ACCEPTS_QUIT_PROP: PCWSTR = w!("LumaClipAcceptsQuit");

/// The id Windows gave [`QUIT_MSG_NAME`]; 0 until the tray thread has registered it.
static QUIT_MSG_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

const IDM_OPEN_STUDIO: usize = 1001;
const IDM_TOGGLE_REPLAY: usize = 1002;
const IDM_SAVE_REPLAY: usize = 1003;
const IDM_DROP_MARKER: usize = 1004;
const IDM_TOGGLE_MANUAL: usize = 1005;
const IDM_TOGGLE_PAUSE: usize = 1006;
const IDM_QUIT: usize = 1007;
const IDM_TAKE_SCREENSHOT: usize = 1008;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecorderEventPayload {
    ReplaySaved {
        clip_id: String,
        file_path: String,
        game_name: String,
        duration_ms: u64,
        notes: Vec<String>,
    },
    /// A save was asked for and there was nothing to save.
    NothingToSave {
        message: String,
    },
    /// The storage rule removed clips; the receipt lists them.
    LibraryTidied {
        receipt: TidyReceipt,
    },
    ThumbnailReady {
        clip_id: String,
        thumbnail_path: String,
    },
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
    /// A save is under way: the same record the telemetry lists it with. One `SaveEnded`
    /// with its id follows.
    SaveStarted {
        save: SaveInProgress,
    },
    /// That save is over; `clip_id` is the clip it made, null when it made none.
    SaveEnded {
        save_id: String,
        clip_id: Option<String>,
    },
}

struct TrayContext {
    app_handle: AppHandle,
    recorder: Arc<RecorderHandle>,
    shutting_down: Arc<AtomicBool>,
    hicon: HICON,
    last_tooltip: Mutex<String>,
}

pub fn open_or_focus_main_window(app_handle: &AppHandle) {
    let handle = app_handle.clone();
    let _ = app_handle.run_on_main_thread(move || {
        if let Some(win) = handle.get_webview_window("main") {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
            return;
        }
        if let Some(win_cfg) = handle.config().app.windows.first() {
            match WebviewWindowBuilder::from_config(&handle, win_cfg) {
                Ok(builder) => match builder.build() {
                    Ok(win) => {
                        let _ = win.show();
                        let _ = win.set_focus();
                    }
                    Err(e) => tracing::error!("Failed to build main WebView window: {e}"),
                },
                Err(e) => tracing::error!("Failed to prepare main WebView builder: {e}"),
            }
        }
    });
}

pub fn spawn_tray_thread(
    app_handle: AppHandle,
    recorder: Arc<RecorderHandle>,
    ui_rx: Receiver<DaemonUiEvent>,
    shutting_down: Arc<AtomicBool>,
) -> Result<()> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();

    std::thread::Builder::new()
        .name("lumaclip-tray".into())
        .spawn(move || {
            let hicon = match tray_hicon() {
                Ok(i) => i,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };

            let tray_hwnd = match create_hidden_tray_window() {
                Ok(h) => h,
                Err(e) => {
                    unsafe {
                        let _ = DestroyIcon(hicon);
                    }
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };

            let ui_queue: Arc<Mutex<VecDeque<DaemonUiEvent>>> =
                Arc::new(Mutex::new(VecDeque::new()));
            let ui_queue_bridge = Arc::clone(&ui_queue);
            let tray_hwnd_raw = tray_hwnd.0 as isize;
            if let Err(e) = std::thread::Builder::new()
                .name("lumaclip-ui-bridge".into())
                .spawn(move || {
                    while let Ok(ev) = ui_rx.recv() {
                        ui_queue_bridge.lock().push_back(ev);
                        unsafe {
                            let _ = PostMessageW(
                                HWND(tray_hwnd_raw as *mut _),
                                WM_APP_UI_EVENT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                })
            {
                unsafe {
                    let _ = DestroyWindow(tray_hwnd);
                    let _ = DestroyIcon(hicon);
                }
                let _ = ready_tx.send(Err(anyhow!("Failed to spawn UI bridge thread: {e}")));
                return;
            }

            let initial_tip = tray_tooltip(&recorder.telemetry_snapshot());
            let tray_ctx = Box::new(TrayContext {
                app_handle: app_handle.clone(),
                recorder: Arc::clone(&recorder),
                shutting_down: Arc::clone(&shutting_down),
                hicon,
                last_tooltip: Mutex::new(initial_tip.clone()),
            });
            let tray_ctx_ptr = Box::into_raw(tray_ctx);
            unsafe {
                SetWindowLongPtrW(tray_hwnd, GWLP_USERDATA, tray_ctx_ptr as isize);
            }

            let wm_taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
            let wm_show_studio = unsafe { RegisterWindowMessageW(WAKE_STUDIO_MSG_NAME) };
            let wm_quit_request = unsafe { RegisterWindowMessageW(QUIT_MSG_NAME) };
            if wm_quit_request != 0 {
                QUIT_MSG_ID.store(wm_quit_request, Ordering::Release);
                unsafe {
                    let _ = SetPropW(
                        tray_hwnd,
                        ACCEPTS_QUIT_PROP,
                        windows::Win32::Foundation::HANDLE(1 as *mut _),
                    );
                }
            }

            if !add_tray_icon(tray_hwnd, hicon, &initial_tip) {
                tracing::warn!(
                    "Initial Shell_NotifyIconW(NIM_ADD) failed; will retry on TaskbarCreated"
                );
            }

            unsafe {
                let _ = SetTimer(tray_hwnd, IDT_TOOLTIP_REFRESH, 2000, None);
            }

            // Register global hotkeys on this Win32 message-pump thread
            let hk_cfg = recorder.config.read().hotkeys.clone();
            let hotkey_warnings = hotkeys::register_hotkeys(&hk_cfg);
            recorder.set_hotkey_warnings(hotkey_warnings);

            let _ = ready_tx.send(Ok(()));

            unsafe {
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    if msg.message == WM_HOTKEY {
                        match msg.wParam.0 as i32 {
                            hotkeys::HK_SAVE_REPLAY => {
                                recorder.send_save_replay(None);
                            }
                            hotkeys::HK_DROP_MARKER => {
                                let _ = recorder.drop_marker(None);
                            }
                            hotkeys::HK_MANUAL_REC => {
                                let _ = recorder.toggle_manual_record();
                            }
                            hotkeys::HK_TOGGLE_REPLAY => {
                                let rec = Arc::clone(&recorder);
                                let next = !rec.telemetry_snapshot().replay_enabled;
                                let _ = std::thread::Builder::new()
                                    .name("lumaclip-tray-toggle".into())
                                    .spawn(move || {
                                        let _ = rec.set_replay_enabled(next);
                                    });
                            }
                            hotkeys::HK_TAKE_SCREENSHOT => {
                                recorder.send_take_screenshot();
                            }
                            _ => {}
                        }
                    } else if msg.message == WM_APP_UI_EVENT {
                        while let Some(ev) = ui_queue.lock().pop_front() {
                            let show_toast = recorder.config.read().show_save_toast;
                            match ev {
                                DaemonUiEvent::ReloadHotkeys => {
                                    let hk = recorder.config.read().hotkeys.clone();
                                    let warnings = hotkeys::re_register_hotkeys(&hk);
                                    recorder.set_hotkey_warnings(warnings);
                                }
                                // Hotkeys belong to this thread, so releasing them for the
                                // Settings hotkey capture has to happen here too.
                                DaemonUiEvent::HotkeysSuspended { suspended: true } => {
                                    hotkeys::unregister_hotkeys();
                                }
                                DaemonUiEvent::HotkeysSuspended { suspended: false } => {
                                    let hk = recorder.config.read().hotkeys.clone();
                                    let warnings = hotkeys::re_register_hotkeys(&hk);
                                    recorder.set_hotkey_warnings(warnings);
                                }
                                DaemonUiEvent::ReplaySaved {
                                    clip_id,
                                    file_path,
                                    game_name,
                                    duration_ms,
                                    notes,
                                } => {
                                    let balloon = show_toast.then(|| {
                                        let fname = std::path::Path::new(&file_path)
                                            .file_name()
                                            .map(|s| s.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| file_path.clone());
                                        format!(
                                            "{game_name} ({:.1}s) -> {fname}",
                                            (duration_ms as f64) / 1000.0
                                        )
                                    });
                                    // The window first: the balloon is a call into the
                                    // Windows shell, which answers when it gets to it.
                                    let _ = app_handle.emit(
                                        "recorder-event",
                                        RecorderEventPayload::ReplaySaved {
                                            clip_id,
                                            file_path,
                                            game_name,
                                            duration_ms,
                                            notes,
                                        },
                                    );
                                    if let Some(body) = balloon {
                                        show_tray_toast(
                                            tray_hwnd,
                                            "LumaClip — Replay Saved",
                                            &body,
                                        );
                                    }
                                }
                                DaemonUiEvent::NothingToSave { message } => {
                                    let _ = app_handle.emit(
                                        "recorder-event",
                                        RecorderEventPayload::NothingToSave {
                                            message: message.clone(),
                                        },
                                    );
                                    show_tray_toast(tray_hwnd, "LumaClip", &message);
                                }
                                DaemonUiEvent::LibraryTidied { receipt } => {
                                    let removed = receipt.removed.len() + receipt.missing;
                                    let _ = app_handle.emit(
                                        "recorder-event",
                                        RecorderEventPayload::LibraryTidied { receipt },
                                    );
                                    let _ = app_handle.emit("library-reconciled", removed);
                                }
                                // No balloon for these two: the window shows a save
                                // that is under way, and the balloon that counts is the
                                // one that says how it ended.
                                DaemonUiEvent::SaveStarted {
                                    save_id,
                                    kind,
                                    game_name,
                                } => {
                                    let _ = app_handle.emit(
                                        "recorder-event",
                                        RecorderEventPayload::SaveStarted {
                                            save: SaveInProgress {
                                                save_id,
                                                kind,
                                                game_name,
                                            },
                                        },
                                    );
                                }
                                DaemonUiEvent::SaveEnded { save_id, clip_id } => {
                                    let _ = app_handle.emit(
                                        "recorder-event",
                                        RecorderEventPayload::SaveEnded { save_id, clip_id },
                                    );
                                }
                                // The signal the library's own check against the files
                                // sends when entries went: the Library reads its list again.
                                DaemonUiEvent::LibraryChanged { removed } => {
                                    let _ = app_handle.emit("library-reconciled", removed);
                                }
                                DaemonUiEvent::ScreenshotSaved {
                                    screenshot_id,
                                    file_path,
                                    game_name,
                                    is_hdr,
                                } => {
                                    // In a game this is the only sign that the key worked.
                                    if show_toast {
                                        let fname = std::path::Path::new(&file_path)
                                            .file_name()
                                            .map(|s| s.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| file_path.clone());
                                        show_tray_toast(
                                            tray_hwnd,
                                            "LumaClip — Screenshot Saved",
                                            &format!("{game_name} -> {fname}"),
                                        );
                                    }
                                    let _ = app_handle.emit(
                                        "recorder-event",
                                        RecorderEventPayload::ScreenshotSaved {
                                            screenshot_id,
                                            file_path,
                                            game_name,
                                            is_hdr,
                                        },
                                    );
                                }
                                DaemonUiEvent::ScreenshotThumbnailReady {
                                    screenshot_id,
                                    thumbnail_path,
                                } => {
                                    let _ = app_handle.emit(
                                        "recorder-event",
                                        RecorderEventPayload::ScreenshotThumbnailReady {
                                            screenshot_id,
                                            thumbnail_path,
                                        },
                                    );
                                }
                                DaemonUiEvent::ThumbnailReady {
                                    clip_id,
                                    thumbnail_path,
                                } => {
                                    let _ = app_handle.emit(
                                        "recorder-event",
                                        RecorderEventPayload::ThumbnailReady {
                                            clip_id,
                                            thumbnail_path,
                                        },
                                    );
                                }
                                DaemonUiEvent::MarkerDropped { label } => {
                                    if show_toast {
                                        show_tray_toast(
                                            tray_hwnd,
                                            "LumaClip — Highlight Pin Dropped",
                                            &label,
                                        );
                                    }
                                    let _ = app_handle.emit(
                                        "recorder-event",
                                        RecorderEventPayload::MarkerDropped { label },
                                    );
                                }
                                DaemonUiEvent::ManualRecordToggled { recording } => {
                                    // The window hears "stopped" before the balloon here
                                    // too. The start of the recording's save, next in
                                    // the queue, is still handed on only when the balloon
                                    // call below has returned (normally at once).
                                    let _ = app_handle.emit(
                                        "recorder-event",
                                        RecorderEventPayload::ManualRecordToggled { recording },
                                    );
                                    if show_toast {
                                        let body = if recording {
                                            "Manual recording started"
                                        } else {
                                            "Manual recording stopped — finalizing MP4"
                                        };
                                        show_tray_toast(
                                            tray_hwnd,
                                            "LumaClip — Manual Recording",
                                            body,
                                        );
                                    }
                                }
                                DaemonUiEvent::ReplayToggled { enabled } => {
                                    let tel = recorder.telemetry_snapshot();
                                    let tip = tray_tooltip(&tel);
                                    *(*tray_ctx_ptr).last_tooltip.lock() = tip.clone();
                                    update_tray_tooltip(tray_hwnd, &tip);
                                    if show_toast {
                                        let body = if enabled {
                                            if tel.active_game.is_none() && tel.width == 0 {
                                                "Instant Replay ON — STANDBY (0% GPU until a game starts)"
                                            } else {
                                                "Instant Replay ON — buffering in background"
                                            }
                                        } else {
                                            "Instant Replay OFF — 0% GPU/CPU/disk"
                                        };
                                        show_tray_toast(
                                            tray_hwnd,
                                            "LumaClip — Instant Replay",
                                            body,
                                        );
                                    }
                                    let _ = app_handle.emit(
                                        "recorder-event",
                                        RecorderEventPayload::ReplayToggled { enabled },
                                    );
                                }
                                DaemonUiEvent::StatusChanged => {
                                    let tel = recorder.telemetry_snapshot();
                                    let tip = tray_tooltip(&tel);
                                    *(*tray_ctx_ptr).last_tooltip.lock() = tip.clone();
                                    update_tray_tooltip(tray_hwnd, &tip);
                                    let _ = app_handle.emit(
                                        "recorder-event",
                                        RecorderEventPayload::StatusChanged,
                                    );
                                }
                                DaemonUiEvent::PipelineError { message } => {
                                    // Always shown: the "notification on replay save"
                                    // setting is for success toasts. With the window closed
                                    // to tray this balloon is the only place a failure
                                    // ("nothing was saved") can reach the user. The window,
                                    // when there is one, is told first.
                                    let _ = app_handle.emit(
                                        "recorder-event",
                                        RecorderEventPayload::PipelineError {
                                            message: message.clone(),
                                        },
                                    );
                                    show_tray_toast(
                                        tray_hwnd,
                                        "LumaClip — Capture Notice",
                                        &message,
                                    );
                                }
                            }
                        }
                    } else if wm_taskbar_created != 0 && msg.message == wm_taskbar_created {
                        let tip = tray_tooltip(&recorder.telemetry_snapshot());
                        *(*tray_ctx_ptr).last_tooltip.lock() = tip.clone();
                        let _ = add_tray_icon(tray_hwnd, hicon, &tip);
                    } else if wm_show_studio != 0 && msg.message == wm_show_studio {
                        open_or_focus_main_window(&app_handle);
                    }

                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                // Clean exit from tray loop
                let _ = KillTimer(tray_hwnd, IDT_TOOLTIP_REFRESH);
                hotkeys::unregister_hotkeys();
                remove_tray_icon(tray_hwnd);
                // Stops capture and waits for the recording and running saves to be
                // written. The window is still there meanwhile: see `TRAY_WINDOW_CLASS`.
                (*tray_ctx_ptr).recorder.shutdown();
                let _ = RemovePropW(tray_hwnd, ACCEPTS_QUIT_PROP);
                let _ = DestroyWindow(tray_hwnd);
                let ctx_box = Box::from_raw(tray_ctx_ptr);
                let _ = DestroyIcon(ctx_box.hicon);
                ctx_box.recorder.shutdown();
                ctx_box.app_handle.exit(0);
            }
        })
        .context("Failed to spawn tray thread")?;

    ready_rx
        .recv()
        .context("Tray thread exited before signaling ready")?
}

fn tray_tooltip(tel: &DaemonTelemetry) -> String {
    if !tel.replay_enabled {
        "LumaClip — Instant Replay OFF (0% GPU/CPU)".to_string()
    } else if tel.active_game.is_none() && tel.width == 0 {
        "LumaClip — STANDBY (Waiting for a game · 0% GPU/Disk)".to_string()
    } else if let Some(ref game) = tel.active_game {
        format!("LumaClip — Capturing: {game}")
    } else {
        "LumaClip — Instant Replay ON".to_string()
    }
}

fn tray_menu_status_text(tel: &DaemonTelemetry) -> String {
    if !tel.replay_enabled {
        "Status: Instant Replay OFF (0% GPU/CPU)".to_string()
    } else if tel.active_game.is_none() && tel.width == 0 {
        "Status: STANDBY (Waiting for a game · 0% GPU/Disk)".to_string()
    } else if let Some(ref game) = tel.active_game {
        format!("Status: Capturing — {game}")
    } else {
        "Status: Instant Replay ON".to_string()
    }
}

fn create_hidden_tray_window() -> Result<HWND> {
    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let class_name = TRAY_WINDOW_CLASS;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("LumaClip Tray"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            None,
            None,
            hinstance,
            None,
        )?;
        Ok(hwnd)
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let _ = lparam.0 as *const CREATESTRUCTW;
        return LRESULT(0);
    }

    let ctx_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayContext;
    if ctx_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ctx = &*ctx_ptr;

    match msg {
        WM_TIMER => {
            if wparam.0 == IDT_TOOLTIP_REFRESH {
                let tip = tray_tooltip(&ctx.recorder.telemetry_snapshot());
                let mut last = ctx.last_tooltip.lock();
                if *last != tip {
                    *last = tip.clone();
                    update_tray_tooltip(hwnd, &tip);
                }
            }
            LRESULT(0)
        }
        WM_APP_TRAY_CALLBACK => {
            let ev = lparam.0 as u32;
            if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                let tel = ctx.recorder.telemetry_snapshot();
                let tip = tray_tooltip(&tel);
                {
                    let mut last = ctx.last_tooltip.lock();
                    if *last != tip {
                        *last = tip.clone();
                        update_tray_tooltip(hwnd, &tip);
                    }
                }
                show_tray_context_menu(hwnd, &ctx.recorder);
            } else if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                open_or_focus_main_window(&ctx.app_handle);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd_id = (wparam.0 & 0xFFFF) as usize;
            match cmd_id {
                IDM_OPEN_STUDIO => {
                    open_or_focus_main_window(&ctx.app_handle);
                }
                IDM_TOGGLE_REPLAY => {
                    let rec = Arc::clone(&ctx.recorder);
                    let next = !rec.telemetry_snapshot().replay_enabled;
                    let _ = std::thread::Builder::new()
                        .name("lumaclip-tray-toggle".into())
                        .spawn(move || {
                            let _ = rec.set_replay_enabled(next);
                        });
                }
                IDM_SAVE_REPLAY => {
                    ctx.recorder.send_save_replay(None);
                }
                IDM_DROP_MARKER => {
                    let _ = ctx.recorder.drop_marker(None);
                }
                IDM_TAKE_SCREENSHOT => {
                    // Not at once: with the whole monitor being captured, the next frame
                    // would still show this menu fading out.
                    let rec = Arc::clone(&ctx.recorder);
                    let _ = std::thread::Builder::new()
                        .name("lumaclip-tray-screenshot".into())
                        .spawn(move || {
                            std::thread::sleep(std::time::Duration::from_millis(350));
                            rec.send_take_screenshot();
                        });
                }
                IDM_TOGGLE_MANUAL => {
                    let _ = ctx.recorder.toggle_manual_record();
                }
                IDM_TOGGLE_PAUSE => {
                    let currently_paused =
                        matches!(ctx.recorder.telemetry_snapshot().state, RecorderState::Paused);
                    let _ = ctx.recorder.set_paused(!currently_paused);
                }
                IDM_QUIT => {
                    ctx.shutting_down.store(true, Ordering::Release);
                    PostQuitMessage(0);
                }
                _ => {}
            }
            LRESULT(0)
        }
        // Shutdown, restart or sign-out. Windows ends the process shortly after these two
        // messages; without them a manual recording in progress existed only as a spill file
        // and replay saves were cut off mid-write.
        WM_QUERYENDSESSION => {
            // Shown on the "closing apps" screen if finishing takes more than a few seconds,
            // and tells Windows to wait rather than kill the process.
            let _ = ShutdownBlockReasonCreate(hwnd, w!("Saving your recording"));
            LRESULT(1)
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                ctx.shutting_down.store(true, Ordering::Release);
                // Stops capture and waits for the recording to be written and for running
                // saves to finish. Safe to call again from the normal exit path.
                ctx.recorder.shutdown();
                // Normally Windows ends the process next. When it does not (an installer's
                // Restart Manager asks apps to close this way), leave through the normal
                // exit path instead of staying in the tray with the recorder stopped.
                PostQuitMessage(0);
            }
            // Also reached with wparam 0 when the user cancelled the shutdown.
            let _ = ShutdownBlockReasonDestroy(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        // An installer or uninstaller asks LumaClip to quit: the same as "Quit" in the
        // tray menu. Answered here and not in the thread's message loop, because while
        // the tray menu is open its own loop delivers messages straight to this function.
        _ if msg != 0 && msg == QUIT_MSG_ID.load(Ordering::Acquire) => {
            ctx.shutting_down.store(true, Ordering::Release);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_tray_context_menu(hwnd: HWND, recorder: &Arc<RecorderHandle>) {
    let hk = recorder.config.read().hotkeys.clone();
    let tel = recorder.telemetry_snapshot();
    let is_paused = matches!(tel.state, RecorderState::Paused);
    let is_manual = matches!(tel.state, RecorderState::ManualRecording);
    let replay_flags = if tel.replay_enabled {
        MF_STRING
    } else {
        MF_STRING | MF_GRAYED
    };

    let Ok(hmenu) = CreatePopupMenu() else {
        return;
    };

    let open_label = to_wide_z("Open LumaClip");
    let status_label = to_wide_z(&tray_menu_status_text(&tel));
    let replay_label = to_wide_z(if tel.replay_enabled {
        "Instant Replay: ON (Click to Turn OFF)"
    } else {
        "Instant Replay: OFF (Click to Turn ON)"
    });
    let save_label = to_wide_z(&format!("Save Replay ({})", hk.save_replay));
    let marker_label = to_wide_z(&format!("Drop Highlight Pin ({})", hk.drop_marker));
    // A screenshot needs a frame: only while a game (or the desktop) is being captured.
    let capturing = matches!(
        tel.state,
        RecorderState::Buffering | RecorderState::ManualRecording
    );
    let screenshot_flags = if capturing {
        MF_STRING
    } else {
        MF_STRING | MF_GRAYED
    };
    let screenshot_label = to_wide_z(&match hk
        .take_screenshot
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(combo) => format!("Take Screenshot ({combo})"),
        None => "Take Screenshot".to_string(),
    });
    let manual_label = to_wide_z(&format!(
        "{} ({})",
        if is_manual {
            "Stop Manual Recording"
        } else {
            "Manual Record"
        },
        hk.toggle_manual_record
    ));
    let pause_label = to_wide_z(if is_paused {
        "Resume Capture"
    } else {
        "Pause Capture"
    });
    let quit_label = to_wide_z("Quit LumaClip");

    let _ = AppendMenuW(hmenu, MF_STRING, IDM_OPEN_STUDIO, PCWSTR(open_label.as_ptr()));
    let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(hmenu, MF_STRING | MF_GRAYED, 0, PCWSTR(status_label.as_ptr()));
    let _ = AppendMenuW(
        hmenu,
        MF_STRING,
        IDM_TOGGLE_REPLAY,
        PCWSTR(replay_label.as_ptr()),
    );
    let _ = AppendMenuW(
        hmenu,
        replay_flags,
        IDM_SAVE_REPLAY,
        PCWSTR(save_label.as_ptr()),
    );
    let _ = AppendMenuW(
        hmenu,
        replay_flags,
        IDM_DROP_MARKER,
        PCWSTR(marker_label.as_ptr()),
    );
    let _ = AppendMenuW(
        hmenu,
        screenshot_flags,
        IDM_TAKE_SCREENSHOT,
        PCWSTR(screenshot_label.as_ptr()),
    );
    let _ = AppendMenuW(
        hmenu,
        replay_flags,
        IDM_TOGGLE_MANUAL,
        PCWSTR(manual_label.as_ptr()),
    );
    let _ = AppendMenuW(
        hmenu,
        replay_flags,
        IDM_TOGGLE_PAUSE,
        PCWSTR(pause_label.as_ptr()),
    );
    let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(hmenu, MF_STRING, IDM_QUIT, PCWSTR(quit_label.as_ptr()));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        hmenu,
        TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    );
    let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(hmenu);
}

fn add_tray_icon(hwnd: HWND, hicon: HICON, tooltip: &str) -> bool {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_UID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_APP_TRAY_CALLBACK,
        hIcon: hicon,
        ..Default::default()
    };
    write_wide_fixed(&mut nid.szTip, tooltip);
    unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() }
}

fn update_tray_tooltip(hwnd: HWND, tooltip: &str) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_UID,
        uFlags: NIF_TIP,
        ..Default::default()
    };
    write_wide_fixed(&mut nid.szTip, tooltip);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn show_tray_toast(hwnd: HWND, title: &str, body: &str) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_UID,
        uFlags: NIF_INFO,
        dwInfoFlags: NIIF_INFO | NIIF_NOSOUND,
        ..Default::default()
    };
    write_wide_fixed(&mut nid.szInfoTitle, title);
    write_wide_fixed(&mut nid.szInfo, body);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_UID,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn write_wide_fixed(dest: &mut [u16], text: &str) {
    dest.fill(0);
    if dest.is_empty() {
        return;
    }
    let max_chars = dest.len() - 1;
    for (dst, ch) in dest[..max_chars].iter_mut().zip(text.encode_utf16()) {
        *dst = ch;
    }
}

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

use windows::Win32::Foundation::HINSTANCE;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, LoadImageW, IMAGE_ICON, LR_DEFAULTCOLOR, SM_CXSMICON,
};

/// The number tauri-build gives the app icon (`icons/icon.ico`) inside the executable.
const APP_ICON_RESOURCE_ID: usize = 32512;

/// The app icon out of the executable, in the picture closest to `size_px`. The caller
/// destroys it.
fn load_app_icon(size_px: i32) -> Option<HICON> {
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let handle = LoadImageW(
            HINSTANCE::from(module),
            PCWSTR(APP_ICON_RESOURCE_ID as *const u16),
            IMAGE_ICON,
            size_px,
            size_px,
            LR_DEFAULTCOLOR,
        )
        .ok()?;
        (!handle.is_invalid()).then_some(HICON(handle.0))
    }
}

/// The icon for the notification area: the app icon in the size Windows shows there at the
/// current display scaling, or the drawn stand-in if the executable has none.
fn tray_hicon() -> Result<HICON> {
    let small = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
    match load_app_icon(small) {
        Some(icon) => Ok(icon),
        None => {
            tracing::warn!("No app icon in the executable; drawing the notification icon");
            build_tray_hicon()
        }
    }
}

fn build_tray_hicon() -> Result<HICON> {
    const SIZE: i32 = 32;
    let mut bgra = vec![0u8; (SIZE * SIZE * 4) as usize];
    let mut mask_bytes = vec![0xFFu8; ((SIZE * SIZE) / 8) as usize];
    let center = (SIZE as f32 - 1.0) * 0.5;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let i = ((y * SIZE + x) * 4) as usize;
            if dist <= 13.8 {
                let bit_idx = (y * SIZE + x) as usize;
                mask_bytes[bit_idx / 8] &= !(1u8 << (7 - (bit_idx % 8)));
                if dist <= 6.2 {
                    bgra[i] = 248;
                    bgra[i + 1] = 189;
                    bgra[i + 2] = 56;
                    bgra[i + 3] = 255;
                } else {
                    bgra[i] = 26;
                    bgra[i + 1] = 20;
                    bgra[i + 2] = 18;
                    bgra[i + 3] = 255;
                }
            }
        }
    }

    unsafe {
        let hbm_color = CreateBitmap(SIZE, SIZE, 1, 32, Some(bgra.as_ptr() as *const _));
        if hbm_color.is_invalid() {
            return Err(anyhow!("CreateBitmap(color) failed for tray icon"));
        }
        let hbm_mask = CreateBitmap(SIZE, SIZE, 1, 1, Some(mask_bytes.as_ptr() as *const _));
        if hbm_mask.is_invalid() {
            let _ = DeleteObject(hbm_color);
            return Err(anyhow!("CreateBitmap(mask) failed for tray icon"));
        }

        let ii = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&ii);
        let _ = DeleteObject(hbm_color);
        let _ = DeleteObject(hbm_mask);
        icon.context("CreateIconIndirect failed for tray icon")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{GetBitmapBits, HGDIOBJ};
    use windows::Win32::UI::WindowsAndMessaging::GetIconInfo;

    /// Blue, green, red, opacity of every pixel of an icon, row by row from the top.
    fn pixels(icon: HICON, size: usize) -> Vec<[u8; 4]> {
        unsafe {
            let mut info = ICONINFO::default();
            GetIconInfo(icon, &mut info).unwrap();
            let mut raw = vec![0u8; size * size * 4];
            let copied = GetBitmapBits(info.hbmColor, raw.len() as i32, raw.as_mut_ptr() as *mut _);
            let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
            let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
            assert_eq!(copied as usize, raw.len(), "the icon is not {size} px at 32 bits");
            raw.chunks_exact(4).map(|p| [p[0], p[1], p[2], p[3]]).collect()
        }
    }

    /// The notification area and the window take the app icon out of the executable. Each
    /// size Windows asks for has to be there under the number this file uses, and has to be
    /// the disc: a bright cyan centre, dark around it, nothing in the corners.
    #[test]
    fn the_app_icon_is_in_the_executable_at_every_size_the_tray_can_ask_for() {
        for size in [16usize, 20, 24, 32, 40, 48] {
            let icon = load_app_icon(size as i32).unwrap_or_else(|| panic!("no {size} px app icon"));
            let px = pixels(icon, size);
            unsafe {
                let _ = DestroyIcon(icon);
            }
            let at = |x: usize, y: usize| px[y * size + x];
            let [b, g, r, a] = at(size / 2, size / 2);
            assert!(b > 200 && g > 150 && r < 80 && a == 255, "{size} px centre: {:?}", at(size / 2, size / 2));
            let [b, g, r, a] = at(size / 2, size * 3 / 4);
            assert!(b < 70 && g < 70 && r < 70 && a == 255, "{size} px disc: {:?}", [b, g, r, a]);
            assert_eq!(at(0, 0)[3], 0, "{size} px: the corner is not transparent");
        }
    }

    /// The window reads these by name (`RecorderUiEvent` in src/types.ts).
    #[test]
    fn the_save_events_reach_the_window_in_the_shape_it_reads() {
        let started = RecorderEventPayload::SaveStarted {
            save: SaveInProgress {
                save_id: "s1".into(),
                kind: lumaclip_core::SaveKind::Replay,
                game_name: "Elden Ring".into(),
            },
        };
        assert_eq!(
            serde_json::to_value(&started).unwrap(),
            serde_json::json!({
                "kind": "save_started",
                "save": { "save_id": "s1", "kind": "replay", "game_name": "Elden Ring" }
            })
        );
        let ended = |clip_id: Option<&str>| {
            serde_json::to_value(RecorderEventPayload::SaveEnded {
                save_id: "s1".into(),
                clip_id: clip_id.map(str::to_string),
            })
            .unwrap()
        };
        assert_eq!(
            ended(Some("c1")),
            serde_json::json!({ "kind": "save_ended", "save_id": "s1", "clip_id": "c1" })
        );
        assert_eq!(
            ended(None),
            serde_json::json!({ "kind": "save_ended", "save_id": "s1", "clip_id": null })
        );
    }
}
