use anyhow::{anyhow, Context, Result};
use lumaclip_core::{AppConfig, LumaClipPaths, RecorderState};
use lumaclip_daemon::{hotkeys, ipc_server, smoke_test, DaemonUiEvent, RecorderHandle};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::process::Command;
use std::sync::Arc;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos,
    GetMessageW, GetWindowLongPtrW, IsIconic, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TrackPopupMenu,
    TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, HICON, ICONINFO, MF_SEPARATOR, MF_STRING,
    MSG, SW_RESTORE, SW_SHOW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WINDOW_EX_STYLE,
    WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_CREATE, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK,
    WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

const WM_APP_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_APP_UI_EVENT: u32 = WM_APP + 11;
const TRAY_ICON_UID: u32 = 1;
const TRAY_TOOLTIP: &str = "LumaClip — RTX 10-bit HDR Replay Daemon";

const IDM_SAVE_REPLAY: usize = 1001;
const IDM_DROP_MARKER: usize = 1002;
const IDM_TOGGLE_MANUAL: usize = 1003;
const IDM_TOGGLE_REPLAY: usize = 1004;
const IDM_OPEN_STUDIO: usize = 1005;
const IDM_TOGGLE_PAUSE: usize = 1006;
const IDM_QUIT: usize = 1007;

struct SingleInstanceMutex(HANDLE);

impl SingleInstanceMutex {
    fn acquire() -> Result<Self> {
        unsafe {
            let handle = CreateMutexW(None, false, w!("Local\\LumaClipDaemonMutex"))
                .context("CreateMutexW failed")?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return Err(anyhow!("Another LumaClip daemon instance is already running"));
            }
            Ok(Self(handle))
        }
    }
}

impl Drop for SingleInstanceMutex {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct TrayContext {
    recorder: Arc<RecorderHandle>,
    hicon: HICON,
}

fn main() -> Result<()> {
    // Required by Windows 11 for IDXGIOutput5::DuplicateOutput1 (HDR) & crisp WGC capture
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,lumaclip_daemon=info".into()),
        )
        .init();

    // Enforce single instance across BOTH normal daemon and `--smoke-test`.
    let _instance_guard = match SingleInstanceMutex::acquire() {
        Ok(g) => g,
        Err(e) => {
            tracing::error!("{e:#}");
            eprintln!("{e}");
            return Err(e);
        }
    };

    let args: Vec<String> = std::env::args().collect();
    let paths = LumaClipPaths::resolve()?;
    let config = AppConfig::load_or_create(&paths.config_file, paths.default_clips_dir.clone())?;

    // CLI live GPU smoke test mode: `lumaclip-daemon --smoke-test 4`
    if let Some(pos) = args.iter().position(|a| a == "--smoke-test") {
        let secs: u64 = args
            .get(pos + 1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(4);
        return smoke_test::run_smoke_test(paths, config, secs);
    }

    tracing::info!("Starting LumaClip background daemon...");

    let main_thread_id = unsafe { GetCurrentThreadId() };
    let hicon = build_tray_hicon()?;
    let tray_hwnd = create_hidden_tray_window()?;

    let (ui_tx, ui_rx) = std::sync::mpsc::channel::<DaemonUiEvent>();
    let ui_queue: Arc<Mutex<VecDeque<DaemonUiEvent>>> = Arc::new(Mutex::new(VecDeque::new()));
    let ui_queue_bridge = Arc::clone(&ui_queue);
    let tray_hwnd_raw = tray_hwnd.0 as isize;
    std::thread::Builder::new()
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
        })?;

    let recorder = Arc::new(RecorderHandle::start(
        paths.clone(),
        config.clone(),
        Some(ui_tx),
    )?);

    let tray_ctx = Box::new(TrayContext {
        recorder: Arc::clone(&recorder),
        hicon,
    });
    let tray_ctx_ptr = Box::into_raw(tray_ctx);
    unsafe {
        SetWindowLongPtrW(tray_hwnd, GWLP_USERDATA, tray_ctx_ptr as isize);
    }

    let wm_taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    if !add_tray_icon(tray_hwnd, hicon, TRAY_TOOLTIP) {
        tracing::warn!(
            "Initial Shell_NotifyIconW(NIM_ADD) failed (Explorer unavailable or still starting); daemon will continue headless and retry on TaskbarCreated"
        );
    }

    // Start Named Pipe IPC server on a lightweight tokio runtime thread
    let ipc_rec = Arc::clone(&recorder);
    let ipc_paths = paths.clone();
    std::thread::Builder::new()
        .name("lumaclip-ipc".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio ipc runtime");
            rt.block_on(ipc_server::run_ipc_server(
                ipc_rec,
                ipc_paths,
                main_thread_id,
            ));
        })?;

    // Register global hotkeys on this Win32 message-pump thread and surface any conflicts.
    let hotkey_warnings = hotkeys::register_hotkeys(&config.hotkeys);
    recorder.set_hotkey_warnings(hotkey_warnings);

    // Event-driven Win32 message loop (~0% idle CPU; blocks in kernel until WM_HOTKEY / tray / IPC event).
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
                        let next = !recorder.telemetry_snapshot().replay_enabled;
                        let _ = recorder.set_replay_enabled(next);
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
                            let hk_cfg = recorder.config.read().hotkeys.clone();
                            let warnings = hotkeys::re_register_hotkeys(&hk_cfg);
                            recorder.set_hotkey_warnings(warnings);
                        }
                        DaemonUiEvent::ReplaySaved {
                            file_path,
                            game_name,
                            duration_ms,
                            ..
                        } if show_toast => {
                            let fname = std::path::Path::new(&file_path)
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or(file_path);
                            show_tray_toast(
                                tray_hwnd,
                                "LumaClip — Replay Saved",
                                &format!(
                                    "{game_name} ({:.1}s) -> {fname}",
                                    (duration_ms as f64) / 1000.0
                                ),
                            );
                        }
                        DaemonUiEvent::ScreenshotSaved {
                            file_path,
                            game_name,
                            ..
                        } if show_toast => {
                            let fname = std::path::Path::new(&file_path)
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or(file_path);
                            show_tray_toast(
                                tray_hwnd,
                                "LumaClip — Screenshot Saved",
                                &format!("{game_name} -> {fname}"),
                            );
                        }
                        DaemonUiEvent::MarkerDropped { label } if show_toast => {
                            show_tray_toast(tray_hwnd, "LumaClip — Highlight Pin Dropped", &label);
                        }
                        DaemonUiEvent::ManualRecordToggled { recording } if show_toast => {
                            let body = if recording {
                                "Manual recording started"
                            } else {
                                "Manual recording stopped — finalizing MP4"
                            };
                            show_tray_toast(tray_hwnd, "LumaClip — Manual Recording", body);
                        }
                        DaemonUiEvent::ReplayToggled { enabled } if show_toast => {
                            let body = if enabled {
                                "Instant Replay ON — buffering in background"
                            } else {
                                "Instant Replay OFF — 0% GPU/CPU/disk"
                            };
                            show_tray_toast(tray_hwnd, "LumaClip — Instant Replay", body);
                        }
                        DaemonUiEvent::PipelineError { message } if show_toast => {
                            show_tray_toast(tray_hwnd, "LumaClip — Pipeline Notice", &message);
                        }
                        _ => {}
                    }
                }
            } else if wm_taskbar_created != 0 && msg.message == wm_taskbar_created {
                if add_tray_icon(tray_hwnd, hicon, TRAY_TOOLTIP) {
                    tracing::info!("Re-registered LumaClip tray icon after TaskbarCreated");
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Clean shutdown: unregister hotkeys, remove tray icon, destroy hidden window, and join pipeline/muxers
        hotkeys::unregister_hotkeys();
        remove_tray_icon(tray_hwnd);
        let _ = DestroyWindow(tray_hwnd);
        let ctx_box = Box::from_raw(tray_ctx_ptr);
        let _ = DestroyIcon(ctx_box.hicon);
        ctx_box.recorder.shutdown();
    }

    Ok(())
}

fn create_hidden_tray_window() -> Result<HWND> {
    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let class_name = w!("LumaClipDaemonTrayWindow");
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
            w!("LumaClip Daemon"),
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
        WM_APP_TRAY_CALLBACK => {
            let ev = lparam.0 as u32;
            if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                show_tray_context_menu(hwnd, &ctx.recorder);
            } else if ev == WM_LBUTTONDBLCLK {
                focus_or_launch_studio();
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd_id = (wparam.0 & 0xFFFF) as usize;
            match cmd_id {
                IDM_SAVE_REPLAY => {
                    ctx.recorder.send_save_replay(None);
                }
                IDM_DROP_MARKER => {
                    let _ = ctx.recorder.drop_marker(None);
                }
                IDM_TOGGLE_MANUAL => {
                    let _ = ctx.recorder.toggle_manual_record();
                }
                IDM_TOGGLE_REPLAY => {
                    let next = !ctx.recorder.telemetry_snapshot().replay_enabled;
                    let _ = ctx.recorder.set_replay_enabled(next);
                }
                IDM_OPEN_STUDIO => {
                    focus_or_launch_studio();
                }
                IDM_TOGGLE_PAUSE => {
                    let currently_paused =
                        matches!(ctx.recorder.telemetry_snapshot().state, RecorderState::Paused);
                    let _ = ctx.recorder.set_paused(!currently_paused);
                }
                IDM_QUIT => {
                    PostQuitMessage(0);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_tray_context_menu(hwnd: HWND, recorder: &Arc<RecorderHandle>) {
    let hk = recorder.config.read().hotkeys.clone();
    let tel = recorder.telemetry_snapshot();
    let is_paused = matches!(tel.state, RecorderState::Paused);
    let is_manual = matches!(tel.state, RecorderState::ManualRecording);

    let Ok(hmenu) = CreatePopupMenu() else {
        return;
    };

    let replay_label = to_wide_z(if tel.replay_enabled {
        "Instant Replay: ON (Click to Turn OFF)"
    } else {
        "Instant Replay: OFF (Click to Turn ON)"
    });
    let save_label = to_wide_z(&format!("Save Replay ({})", hk.save_replay));
    let marker_label = to_wide_z(&format!("Drop Highlight Pin ({})", hk.drop_marker));
    let manual_label = to_wide_z(&format!(
        "{} ({})",
        if is_manual {
            "Stop Manual Recording"
        } else {
            "Start Manual Recording"
        },
        hk.toggle_manual_record
    ));
    let studio_label = to_wide_z("Open LumaClip Studio");
    let pause_label = to_wide_z(if is_paused {
        "Resume Capture"
    } else {
        "Pause Capture"
    });
    let quit_label = to_wide_z("Quit LumaClip");

    let _ = AppendMenuW(hmenu, MF_STRING, IDM_TOGGLE_REPLAY, PCWSTR(replay_label.as_ptr()));
    let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(hmenu, MF_STRING, IDM_SAVE_REPLAY, PCWSTR(save_label.as_ptr()));
    let _ = AppendMenuW(
        hmenu,
        MF_STRING,
        IDM_DROP_MARKER,
        PCWSTR(marker_label.as_ptr()),
    );
    let _ = AppendMenuW(
        hmenu,
        MF_STRING,
        IDM_TOGGLE_MANUAL,
        PCWSTR(manual_label.as_ptr()),
    );
    let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(hmenu, MF_STRING, IDM_OPEN_STUDIO, PCWSTR(studio_label.as_ptr()));
    let _ = AppendMenuW(hmenu, MF_STRING, IDM_TOGGLE_PAUSE, PCWSTR(pause_label.as_ptr()));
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
    let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
    if !ok.as_bool() {
        tracing::warn!("Shell_NotifyIconW(NIM_ADD) returned false");
        return false;
    }
    true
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

fn focus_or_launch_studio() {
    unsafe {
        if let Ok(existing) = FindWindowW(None, w!("LumaClip")) {
            if !existing.0.is_null() {
                if IsIconic(existing).as_bool() {
                    let _ = ShowWindow(existing, SW_RESTORE);
                } else {
                    let _ = ShowWindow(existing, SW_SHOW);
                }
                let _ = SetForegroundWindow(existing);
                return;
            }
        }
        if let Ok(existing) = FindWindowW(None, w!("LumaClip Studio")) {
            if !existing.0.is_null() {
                if IsIconic(existing).as_bool() {
                    let _ = ShowWindow(existing, SW_RESTORE);
                } else {
                    let _ = ShowWindow(existing, SW_SHOW);
                }
                let _ = SetForegroundWindow(existing);
                return;
            }
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in ["LumaClip.exe", "lumaclip-studio.exe"] {
                let studio = dir.join(name);
                if studio.exists() {
                    let _ = Command::new(studio).spawn();
                    return;
                }
            }
        }
    }
    tracing::info!("LumaClip Studio binary not found next to daemon binary");
}
