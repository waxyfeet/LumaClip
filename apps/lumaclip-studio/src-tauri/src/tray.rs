//! The icon in the notification area: the light, its menu and the balloons.
//!
//! Three threads share the work, so that none of them waits for another:
//! - this one owns the icon and the window behind it. Whatever reaches it is answered in
//!   the window procedure: an open menu or message box runs a message loop of its own,
//!   which delivers to windows and drops everything else;
//! - `events.rs` passes on what the recorder reports;
//! - `keys.rs` has the global keys.

use crate::light::{self, Picture, Taskbar};
use crate::state::StudioState;
use crate::tray_menu::{self, Choice, Line, NewestClip};
use crate::{events, keys, main_window};
use anyhow::{Context, Result};
use lumaclip_core::{ClipQuery, DaemonTelemetry, Lamp, RecorderHealth};
use lumaclip_daemon::hotkeys::{
    HK_DROP_MARKER, HK_MANUAL_REC, HK_SAVE_LAST_30, HK_SAVE_REPLAY, HK_TAKE_SCREENSHOT,
    HK_TOGGLE_REPLAY,
};
use lumaclip_daemon::{DaemonUiEvent, RecorderHandle};
use parking_lot::Mutex;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WAIT_FAILED, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::System::Threading::INFINITE;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW, NOTIFY_ICON_DATA_FLAGS, NOTIFY_ICON_MESSAGE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, EndMenu, GetCursorPos, GetMessageW, GetWindowLongPtrW, KillTimer,
    LoadImageW, MessageBoxW, MsgWaitForMultipleObjects, PeekMessageW, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, RemovePropW, SetForegroundWindow,
    SetPropW, SetTimer, SetWindowLongPtrW, TrackPopupMenu, GWLP_USERDATA, HICON, IDYES, IMAGE_ICON,
    LR_DEFAULTCOLOR, MB_DEFBUTTON2, MB_ICONQUESTION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO,
    MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, PM_REMOVE, QS_ALLINPUT, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WM_APP, WM_COMMAND, WM_CONTEXTMENU,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENDSESSION, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NULL, WM_QUERYENDSESSION, WM_QUIT, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW,
    WS_OVERLAPPEDWINDOW,
};

/// Something happened to the icon (mouse, keyboard).
const WM_APP_ICON: u32 = WM_APP + 1;
/// The recorder's status may have changed.
const WM_APP_LOOK: u32 = WM_APP + 2;
/// There is a balloon to show.
const WM_APP_BALLOON: u32 = WM_APP + 3;
/// Another window has come to the front.
const WM_APP_FRONT: u32 = WM_APP + 4;

const TRAY_ICON_UID: u32 = 1;
/// The recorder is asked how it is doing this often. It cannot say by itself that nothing
/// arrives any more.
const LOOK_EVERY_MS: u32 = 2000;
/// However much is reported, the status is looked at no more often than this.
const LOOK_AT_MOST_EVERY: Duration = Duration::from_secs(1);
const TIMER_LOOK: usize = 1;
const TIMER_LOOK_SOON: usize = 2;

pub const WAKE_STUDIO_MSG_NAME: PCWSTR = w!("LumaClipShowStudio");

/// The installer and uninstaller find the tray window by its class, see from the
/// property that this version understands the request, and post the registered message.
/// LumaClip then quits as it does for "Quit" in the tray menu: capture stops, running saves
/// finish, a recording in progress is written, or left for the next start when it is long.
/// (They used to end the process after 0.9 s.) The three names are repeated in the
/// installer; a test compares them.
///
/// The window and its property stay until that is done, so an installer started while
/// LumaClip is already quitting still finds it and waits.
pub const TRAY_WINDOW_CLASS: PCWSTR = w!("LumaClipUnifiedTrayWindow");
pub const QUIT_MSG_NAME: PCWSTR = w!("LumaClipQuit");
pub const ACCEPTS_QUIT_PROP: PCWSTR = w!("LumaClipAcceptsQuit");
/// How many jobs are waiting or running, as a property of the same window; it has none
/// when all are done. The installer asks the user before it ends them.
pub const UNFINISHED_JOBS_PROP: PCWSTR = w!("LumaClip.UnfinishedJobs");

/// The window behind the icon, for the program's other threads; 0 until there is one.
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// Balloons that wait for the icon's thread, or for the icon.
static BALLOONS: Mutex<VecDeque<(String, String)>> = Mutex::new(VecDeque::new());

fn tell(message: u32) {
    let window = WINDOW.load(Ordering::Acquire);
    if window != 0 {
        unsafe {
            let _ = PostMessageW(HWND(window as *mut _), message, WPARAM(0), LPARAM(0));
        }
    }
}

/// The recorder's status may have changed: the light is looked at soon.
pub(crate) fn look() {
    tell(WM_APP_LOOK);
}

/// Another window has come to the front: LumaClip's own may have to wake up.
pub(crate) fn front_window_changed() {
    tell(WM_APP_FRONT);
}

/// Shows a balloon at the icon, as soon as there is an icon.
pub(crate) fn balloon(title: &str, body: &str) {
    let mut waiting = BALLOONS.lock();
    // Without an icon for a long time only the newest ones are still worth reading.
    if waiting.len() >= 4 {
        waiting.pop_front();
    }
    waiting.push_back((title.to_string(), body.to_string()));
    drop(waiting);
    tell(WM_APP_BALLOON);
}

struct TrayContext {
    app: AppHandle,
    recorder: Arc<RecorderHandle>,
    shutting_down: Arc<AtomicBool>,
    /// For what a menu line has to say, on the way the recorder's own events take.
    notices: Sender<DaemonUiEvent>,
    taskbar_created: u32,
    open_window: u32,
    quit: u32,
    /// Read and written in short steps, never held across a call into Windows: that can
    /// deliver the next message to this window before it returns.
    icon: Cell<Option<(Picture, Taskbar, HICON)>>,
    tip: RefCell<String>,
    on_taskbar: Cell<bool>,
    taskbar: Cell<Taskbar>,
    /// Looks left at which the taskbar's size and colour are asked for again.
    taskbar_checks: Cell<u8>,
    looked_at: Cell<Instant>,
    stopped: RefCell<StoppedNotice>,
    playing: Cell<bool>,
    asking_to_quit: Cell<bool>,
    /// LumaClip ends as soon as the last films are written: see [`finish`].
    finishing: Cell<bool>,
    told_so: Cell<Option<Instant>>,
}

pub fn spawn_tray_thread(
    app: AppHandle,
    recorder: Arc<RecorderHandle>,
    ui_tx: Sender<DaemonUiEvent>,
    ui_rx: Receiver<DaemonUiEvent>,
    shutting_down: Arc<AtomicBool>,
) -> Result<()> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();

    std::thread::Builder::new()
        .name("lumaclip-tray".into())
        .spawn(move || {
            let hwnd = match create_hidden_tray_window() {
                Ok(h) => h,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            let register = |name| unsafe { RegisterWindowMessageW(name) };
            let ctx = Box::into_raw(Box::new(TrayContext {
                app: app.clone(),
                recorder: Arc::clone(&recorder),
                shutting_down,
                notices: ui_tx.clone(),
                taskbar_created: register(w!("TaskbarCreated")),
                open_window: register(WAKE_STUDIO_MSG_NAME),
                quit: register(QUIT_MSG_NAME),
                icon: Cell::new(None),
                tip: RefCell::default(),
                on_taskbar: Cell::new(false),
                taskbar: Cell::new(light::taskbar()),
                taskbar_checks: Cell::new(0),
                looked_at: Cell::new(Instant::now()),
                stopped: RefCell::default(),
                playing: Cell::new(false),
                asking_to_quit: Cell::new(false),
                finishing: Cell::new(false),
                told_so: Cell::new(None),
            }));
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx as isize);
                if (*ctx).quit != 0 {
                    let _ = SetPropW(hwnd, ACCEPTS_QUIT_PROP, HANDLE(1 as *mut _));
                }
                WINDOW.store(hwnd.0 as isize, Ordering::Release);
                look_at_status(&*ctx, hwnd, true);
                if !(*ctx).on_taskbar.get() {
                    tracing::warn!("The icon could not be added to the taskbar yet; trying again");
                }
                SetTimer(hwnd, TIMER_LOOK, LOOK_EVERY_MS, None);
            }

            let started = events::spawn(app.clone(), Arc::clone(&recorder), ui_rx)
                .and_then(|()| keys::spawn(Arc::clone(&recorder), ui_tx));
            let running = started.is_ok();
            let _ = ready_tx.send(started);

            unsafe {
                let mut msg = MSG::default();
                while running && GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    DispatchMessageW(&msg);
                }

                let _ = KillTimer(hwnd, TIMER_LOOK);
                keys::stop();
                finish(&*ctx, hwnd);
                WINDOW.store(0, Ordering::Release);
                remove_icon(hwnd);
                show_unfinished_jobs(hwnd, 0);
                let _ = RemovePropW(hwnd, ACCEPTS_QUIT_PROP);
                let _ = DestroyWindow(hwnd);
                let ctx = Box::from_raw(ctx);
                if let Some((_, _, icon)) = ctx.icon.get() {
                    let _ = DestroyIcon(icon);
                }
                if running {
                    ctx.app.exit(0);
                }
            }
        })
        .context("Failed to spawn tray thread")?;

    ready_rx
        .recv()
        .context("Tray thread exited before signaling ready")?
}

/// Stops capture and waits until the recording and running saves are written. The icon says
/// so meanwhile, and the window behind it goes on answering: see also `TRAY_WINDOW_CLASS`.
fn finish(ctx: &TrayContext, hwnd: HWND) {
    ctx.finishing.set(true);
    look_at_status(ctx, hwnd, true);
    let app = ctx.app.clone();
    let work = std::thread::Builder::new()
        .name("lumaclip-finish".into())
        .spawn(move || wind_down(&app));
    match work {
        Ok(work) => drop(answer_while(work)),
        Err(_) => wind_down(&ctx.app),
    }
}

/// Answers the windows of this thread until `work` is done.
fn answer_while<T>(work: JoinHandle<T>) -> std::thread::Result<T> {
    let done = HANDLE(work.as_raw_handle());
    let mut msg = MSG::default();
    unsafe {
        loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                // The thread is about to end anyway.
                if msg.message != WM_QUIT {
                    DispatchMessageW(&msg);
                }
            }
            // Until there is a message, or until the work is done.
            let woken = MsgWaitForMultipleObjects(Some(&[done]), false, INFINITE, QS_ALLINPUT);
            if woken == WAIT_OBJECT_0 || woken == WAIT_FAILED {
                return work.join();
            }
        }
    }
}

/// Writes what must not be lost, the footage first. When Windows signs out, this thread and
/// the window's both come here, in either order, and the window's then ends the program:
/// whoever is second waits until the first is done.
pub(crate) fn wind_down(app: &AppHandle) {
    static DONE: OnceLock<()> = OnceLock::new();
    let state = app.state::<StudioState>();
    // Each time: a setting that was changed meanwhile may have started it again.
    state.recorder.shutdown();
    DONE.get_or_init(|| {
        crate::sessions::finish();
        main_window::remember(&state.paths.config_dir);
        state.jobs.stop_all();
    });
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
    let ctx_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayContext;
    if ctx_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ctx = &*ctx_ptr;

    if ctx.finishing.get() && wants_something(ctx.open_window, msg, lparam) {
        say_that_it_finishes(ctx);
        return LRESULT(0);
    }
    match msg {
        WM_TIMER => {
            if wparam.0 == TIMER_LOOK_SOON {
                let _ = KillTimer(hwnd, TIMER_LOOK_SOON);
            }
            look_at_status(ctx, hwnd, false);
        }
        WM_APP_LOOK => {
            let since = ctx.looked_at.get().elapsed();
            if since >= LOOK_AT_MOST_EVERY {
                look_at_status(ctx, hwnd, false);
            } else {
                let rest = LOOK_AT_MOST_EVERY - since;
                SetTimer(hwnd, TIMER_LOOK_SOON, rest.as_millis() as u32 + 1, None);
            }
        }
        WM_APP_BALLOON => show_waiting_balloons(ctx, hwnd),
        WM_APP_FRONT => main_window::rest_behind_a_game(&ctx.app, ctx.playing.get()),
        WM_APP_ICON => match lparam.0 as u32 {
            // The tooltip is about to be read.
            WM_MOUSEMOVE if ctx.looked_at.get().elapsed() >= LOOK_AT_MOST_EVERY => {
                look_at_status(ctx, hwnd, true)
            }
            WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(ctx, hwnd),
            // What a balloon is about is in the window.
            WM_LBUTTONUP | WM_LBUTTONDBLCLK | NIN_BALLOONUSERCLICK => main_window::open_or_focus(&ctx.app),
            _ => {}
        },
        WM_COMMAND => {
            if let Some(choice) = Choice::from_id(wparam.0 & 0xFFFF) {
                choose(ctx, choice);
            }
        }
        // Shutdown, restart or sign-out. Windows ends the process shortly after these two
        // messages; without them a manual recording in progress existed only as a spill file
        // and replay saves were cut off mid-write.
        WM_QUERYENDSESSION => {
            // Shown on the "closing apps" screen if finishing takes more than a few seconds,
            // and tells Windows to wait rather than kill the process.
            let _ = ShutdownBlockReasonCreate(hwnd, w!("Saving your recording"));
            return LRESULT(1);
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                ctx.shutting_down.store(true, Ordering::Release);
                // Stops capture and waits for the recording to be written and for running
                // saves to finish. Safe to call again from the normal exit path.
                wind_down(&ctx.app);
                // Normally Windows ends the process next. When it does not (an installer's
                // Restart Manager asks apps to close this way), leave through the normal
                // exit path instead of staying in the tray with the recorder stopped.
                quit(ctx);
            }
            // Also reached with wparam 0 when the user cancelled the shutdown.
            let _ = ShutdownBlockReasonDestroy(hwnd);
        }
        WM_SETTINGCHANGE | WM_DISPLAYCHANGE | WM_DPICHANGED => {
            // The taskbar follows in its own time, so it is asked again at the next looks.
            ctx.taskbar_checks.set(2);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        _ if msg != 0 && msg == ctx.taskbar_created => {
            // A new taskbar has no icon of ours.
            ctx.on_taskbar.set(false);
            ctx.taskbar_checks.set(2);
            look_at_status(ctx, hwnd, true);
        }
        _ if msg != 0 && msg == ctx.open_window => main_window::open_or_focus(&ctx.app),
        // An installer or uninstaller asks LumaClip to quit. There may be nobody to answer
        // a question, so none is asked.
        _ if msg != 0 && msg == ctx.quit => quit(ctx),
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    LRESULT(0)
}

/// The menu or LumaClip's window. A second start asks for the window as well, with the
/// message `open_window`.
fn wants_something(open_window: u32, msg: u32, lparam: LPARAM) -> bool {
    use windows::Win32::UI::Shell::NIN_BALLOONUSERCLICK;
    const CLICKS: [u32; 5] =
        [WM_RBUTTONUP, WM_CONTEXTMENU, WM_LBUTTONUP, WM_LBUTTONDBLCLK, NIN_BALLOONUSERCLICK];
    match msg {
        WM_APP_ICON => CLICKS.contains(&(lparam.0 as u32)),
        WM_COMMAND => true,
        _ => msg != 0 && msg == open_window,
    }
}

/// Once for a double click, and not for each of many.
fn say_that_it_finishes(ctx: &TrayContext) {
    let now = Instant::now();
    if ctx.told_so.get().is_none_or(|told| now - told >= Duration::from_secs(5)) {
        ctx.told_so.set(Some(now));
        let (title, body) = tray_menu::STILL_FINISHING;
        balloon(title, body);
    }
}

unsafe fn quit(ctx: &TrayContext) {
    ctx.shutting_down.store(true, Ordering::Release);
    // An open menu would take the message that ends this thread for itself.
    let _ = EndMenu();
    PostQuitMessage(0);
}

/// Looks at how the recorder is doing and changes on the taskbar what is no longer true.
/// `exact`: the tooltip is being read, so its clocks have to be right as well.
fn look_at_status(ctx: &TrayContext, hwnd: HWND, exact: bool) {
    ctx.looked_at.set(Instant::now());
    if ctx.taskbar_checks.get() > 0 {
        ctx.taskbar_checks.set(ctx.taskbar_checks.get() - 1);
        ctx.taskbar.set(light::taskbar());
    }
    if ctx.finishing.get() {
        return show_light(ctx, hwnd, &tray_menu::finishing(), exact);
    }
    let status = ctx.recorder.telemetry_snapshot();
    show_light(ctx, hwnd, &status.health, exact);

    ctx.playing.set(status.active_game.is_some());
    main_window::rest_behind_a_game(&ctx.app, ctx.playing.get());
    show_unfinished_jobs(hwnd, ctx.app.state::<StudioState>().jobs.unfinished().len());

    let notice = ctx.stopped.borrow_mut().due(&status, Instant::now());
    if let Some((title, body)) = notice {
        balloon(&title, &body);
    }
}

/// For the installer: see [`UNFINISHED_JOBS_PROP`].
fn show_unfinished_jobs(hwnd: HWND, jobs: usize) {
    unsafe {
        if jobs > 0 {
            let _ = SetPropW(hwnd, UNFINISHED_JOBS_PROP, HANDLE(jobs as *mut _));
        } else {
            let _ = RemovePropW(hwnd, UNFINISHED_JOBS_PROP);
        }
    }
}

fn show_light(ctx: &TrayContext, hwnd: HWND, health: &RecorderHealth, exact: bool) {
    let (picture, taskbar) = (light::picture_for(health), ctx.taskbar.get());
    let tip = tray_menu::tooltip(health);
    let before = ctx.icon.get();
    let same_picture = before.is_some_and(|(p, t, _)| (p, t) == (picture, taskbar));
    let same_tip = {
        let shown = ctx.tip.borrow();
        *shown == tip || (!exact && same_but_for_digits(&shown, &tip))
    };
    if ctx.on_taskbar.get() && same_picture && same_tip {
        return;
    }

    let icon = match before {
        Some((_, _, icon)) if same_picture => icon,
        _ => match light::icon(picture, taskbar) {
            Ok(icon) => icon,
            // Out of drawing resources. The program's own icon is better than none.
            Err(e) => match load_app_icon(taskbar.icon_px) {
                Some(icon) => icon,
                None => return tracing::warn!("The light could not be drawn: {e:#}"),
            },
        },
    };
    ctx.icon.set(Some((picture, taskbar, icon)));
    ctx.tip.replace(tip.clone());

    let mut nid = icon_data(hwnd, NIF_MESSAGE | NIF_ICON | NIF_TIP);
    nid.uCallbackMessage = WM_APP_ICON;
    nid.hIcon = icon;
    write_wide_fixed(&mut nid.szTip, &tip);
    // An icon that Windows does not know (yet, or any more) is added. When that fails too,
    // the taskbar is not there or too busy: the next look tries again.
    let was_there = ctx.on_taskbar.get();
    let shown = if was_there {
        notify(NIM_MODIFY, &nid) || notify(NIM_ADD, &nid)
    } else {
        notify(NIM_ADD, &nid) || notify(NIM_MODIFY, &nid)
    };
    ctx.on_taskbar.set(shown);
    if let Some((_, _, old)) = before.filter(|(_, _, old)| *old != icon) {
        unsafe {
            let _ = DestroyIcon(old);
        }
    }
    if shown && !was_there {
        show_waiting_balloons(ctx, hwnd);
    }
}

/// Two texts that differ in their clocks only. The taskbar is not bothered with every
/// second of "recording 12:40": that text is made exact when the mouse gets there.
fn same_but_for_digits(a: &str, b: &str) -> bool {
    let words = |s: &'_ str| s.chars().filter(|c| !c.is_ascii_digit()).collect::<String>();
    words(a) == words(b)
}

/// Decides when a balloon says that nothing is being recorded: the light alone is not seen
/// in a game.
#[derive(Default)]
struct StoppedNotice {
    since: Option<Instant>,
    /// The causes already told, and when.
    told: Vec<(String, Instant)>,
}

/// It has to last until the next look. Changing the resolution stops it for a moment too.
const STOPPED_FOR: Duration = Duration::from_millis(1500);
const NOT_AGAIN_FOR: Duration = Duration::from_secs(10 * 60);

impl StoppedNotice {
    /// Title and text of the balloon that is due now.
    fn due(&mut self, status: &DaemonTelemetry, now: Instant) -> Option<(String, String)> {
        let health = &status.health;
        let playing = status.active_game.is_some() || health.game.is_some();
        if health.lamp != Lamp::Stopped || !playing {
            self.since = None;
            return None;
        }
        let since = *self.since.get_or_insert(now);
        self.told.retain(|(_, at)| now.saturating_duration_since(*at) < NOT_AGAIN_FOR);
        let worst = health.problems.first();
        let cause = worst.map_or("", |p| p.code.as_str());
        if now.saturating_duration_since(since) < STOPPED_FOR || self.told.iter().any(|(c, _)| c == cause) {
            return None;
        }
        self.told.push((cause.to_string(), now));
        let text = worst.map_or(&health.line, |p| &p.text);
        Some((health.title.clone(), text.clone()))
    }
}

unsafe fn show_menu(ctx: &TrayContext, hwnd: HWND) {
    let status = ctx.recorder.telemetry_snapshot();
    let keys = ctx.recorder.config.read().hotkeys.clone();
    let newest = newest_clip(&ctx.app.state::<StudioState>());
    let lines = tray_menu::lines(&status, &keys, newest.as_ref(), keys::recording(&status));

    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    for line in &lines {
        let (flags, id, text) = match line {
            Line::Rule => (MF_SEPARATOR, 0, String::new()),
            Line::Status(text) => (MF_STRING | MF_GRAYED, 0, tray_menu::as_menu_text(text, None)),
            Line::Item { choice, text, key, enabled, ticked } => {
                let mut flags = MF_STRING;
                if !enabled {
                    flags |= MF_GRAYED;
                }
                if *ticked {
                    flags |= MF_CHECKED;
                }
                (flags, *choice as usize, tray_menu::as_menu_text(text, key.as_deref()))
            }
        };
        let _ = AppendMenuW(menu, flags, id, PCWSTR(to_wide_z(&text).as_ptr()));
    }

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        menu,
        TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    );
    let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
}

/// The menu does not wait for a Library that is busy: without an answer the line about the
/// newest clip is grey.
fn newest_clip(state: &StudioState) -> Option<NewestClip> {
    let query = ClipQuery { limit: Some(1), ..Default::default() };
    let clip = state.db.try_lock().ok()?.list_clips(&query).ok()?.into_iter().next()?;
    Some(NewestClip {
        title: clip.title,
        secs: (clip.duration_ms / 1000) as u32,
    })
}

unsafe fn choose(ctx: &TrayContext, choice: Choice) {
    let act = |action| keys::act(action, &ctx.recorder, &ctx.notices);
    match choice {
        Choice::Save => act(HK_SAVE_REPLAY),
        Choice::SaveLast30 => act(HK_SAVE_LAST_30),
        Choice::Mark => act(HK_DROP_MARKER),
        Choice::Record => act(HK_MANUAL_REC),
        Choice::InstantReplay => act(HK_TOGGLE_REPLAY),
        Choice::Picture => {
            // Not at once: with the whole monitor being captured, the next frame
            // would still show this menu fading out.
            let (recorder, notices) = (Arc::clone(&ctx.recorder), ctx.notices.clone());
            let _ = std::thread::Builder::new()
                .name("lumaclip-tray-screenshot".into())
                .spawn(move || {
                    std::thread::sleep(Duration::from_millis(350));
                    keys::act(HK_TAKE_SCREENSHOT, &recorder, &notices);
                });
        }
        Choice::CopyForDiscord => {
            let app = ctx.app.clone();
            let _ = std::thread::Builder::new()
                .name("lumaclip-tray-copy".into())
                .spawn(move || {
                    if let Err(e) = crate::jobs::copy_end_of_newest_clip(&app, tray_menu::SHORT_SECS) {
                        balloon("The copy was not made", &e);
                    }
                });
        }
        Choice::OffUntilNextGame => {
            keys::in_background(&ctx.recorder, |recorder| recorder.pause_until_next_game())
        }
        Choice::RecordAgain => {
            keys::in_background(&ctx.recorder, |recorder| recorder.set_paused(false))
        }
        Choice::Open => main_window::open_or_focus(&ctx.app),
        Choice::Quit => {
            // The question is open already.
            if ctx.asking_to_quit.replace(true) {
                return;
            }
            let unfinished = ctx.app.state::<StudioState>().jobs.unfinished();
            let sure = tray_menu::quit_question(&unfinished).map_or(true, |question| {
                MessageBoxW(
                    None,
                    PCWSTR(to_wide_z(&question).as_ptr()),
                    w!("LumaClip"),
                    MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_SETFOREGROUND | MB_TOPMOST,
                ) == IDYES
            });
            ctx.asking_to_quit.set(false);
            if sure {
                quit(ctx);
            }
        }
    }
}

fn show_waiting_balloons(ctx: &TrayContext, hwnd: HWND) {
    while ctx.on_taskbar.get() {
        let Some((title, body)) = BALLOONS.lock().pop_front() else {
            return;
        };
        let mut nid = icon_data(hwnd, NIF_INFO);
        nid.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
        write_wide_fixed(&mut nid.szInfoTitle, &title);
        write_wide_fixed(&mut nid.szInfo, &body);
        ctx.recorder.notice_comes();
        notify(NIM_MODIFY, &nid);
    }
}

fn icon_data(hwnd: HWND, flags: NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_UID,
        uFlags: flags,
        ..Default::default()
    }
}

fn notify(message: NOTIFY_ICON_MESSAGE, nid: &NOTIFYICONDATAW) -> bool {
    unsafe { Shell_NotifyIconW(message, nid).as_bool() }
}

fn remove_icon(hwnd: HWND) {
    notify(NIM_DELETE, &icon_data(hwnd, NOTIFY_ICON_DATA_FLAGS(0)));
}

/// Copies a text into a field of fixed size, shortened when it does not fit.
fn write_wide_fixed(dest: &mut [u16], text: &str) {
    dest.fill(0);
    let text = tray_menu::shorten(text, dest.len().saturating_sub(1));
    for (dst, ch) in dest.iter_mut().zip(text.encode_utf16()) {
        *dst = ch;
    }
}

fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use lumaclip_core::{HealthProblem, RecorderHealth};
    use windows::Win32::Graphics::Gdi::{DeleteObject, GetBitmapBits, HGDIOBJ};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetIconInfo, GetPropW, HWND_MESSAGE, ICONINFO, WINDOW_STYLE,
    };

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

    /// The window and the taskbar button take the app icon out of the executable. Each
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

    fn stopped(code: &str) -> DaemonTelemetry {
        DaemonTelemetry {
            active_game: Some("Hades II".into()),
            health: RecorderHealth {
                lamp: Lamp::Stopped,
                title: "Not recording".into(),
                line: "No pictures are arriving".into(),
                problems: vec![HealthProblem {
                    code: code.into(),
                    short: String::new(),
                    text: "No pictures are arriving.".into(),
                    fix: None,
                }],
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// The light was gone at once after Quit while LumaClip still wrote for minutes, and a
    /// second start did nothing without a word.
    #[test]
    fn the_icon_says_that_lumaclip_finishes_and_goes_on_answering() {
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{
            PostThreadMessageW, SendMessageTimeoutW, SMTO_NORMAL, WM_GETTEXTLENGTH,
        };
        assert_eq!(tray_menu::tooltip(&tray_menu::finishing()), "LumaClip\nFinishing ...");
        assert_eq!(
            light::picture_for(&tray_menu::finishing()),
            Picture::Ring { filled: 0, disc: light::Disc::None }
        );
        unsafe {
            // A window of a kind Windows itself has; nobody sees it.
            let window =
                CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("icon"), WINDOW_STYLE(0), 0, 0, 0, 0, HWND_MESSAGE, None, None, None)
                    .unwrap();
            let (address, thread) = (window.0 as isize, GetCurrentThreadId());
            let work = std::thread::spawn(move || {
                let answers = || {
                    let mut length = 0;
                    let (to, none) = (HWND(address as *mut _), (WPARAM(0), LPARAM(0)));
                    SendMessageTimeoutW(to, WM_GETTEXTLENGTH, none.0, none.1, SMTO_NORMAL, 10_000, Some(&mut length));
                    length == 4
                };
                let before = answers();
                // The installer may ask LumaClip to quit as well.
                PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0)).unwrap();
                (before, answers())
            });
            assert_eq!(answer_while(work).unwrap(), (true, true));
            DestroyWindow(window).unwrap();
        }
    }

    /// The window would be gone again at once, and it would bring the keys back.
    #[test]
    fn nothing_opens_the_window_while_lumaclip_finishes() {
        use windows::Win32::UI::Shell::NIN_BALLOONUSERCLICK;
        const OPEN_WINDOW: u32 = 0xC123;
        let is_answered = |msg, lparam: u32| wants_something(OPEN_WINDOW, msg, LPARAM(lparam as isize));
        for click in [WM_LBUTTONUP, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WM_CONTEXTMENU, NIN_BALLOONUSERCLICK] {
            assert!(is_answered(WM_APP_ICON, click), "{click}");
        }
        assert!(is_answered(WM_COMMAND, 0) && is_answered(OPEN_WINDOW, 0));
        // The tooltip, signing out and everything else go on as always.
        assert!(!is_answered(WM_APP_ICON, WM_MOUSEMOVE) && !is_answered(WM_ENDSESSION, 0));
        assert!(!wants_something(0, 0, LPARAM(0)), "a message that Windows did not register");
    }

    #[test]
    fn the_installer_can_see_how_many_jobs_are_unfinished() {
        unsafe {
            // A window of a kind Windows itself has; nobody sees it.
            let window =
                CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), None, WINDOW_STYLE(0), 0, 0, 0, 0, HWND_MESSAGE, None, None, None)
                    .unwrap();
            for (jobs, seen) in [(0, 0), (2, 2), (1, 1), (0, 0)] {
                show_unfinished_jobs(window, jobs);
                assert_eq!(GetPropW(window, w!("LumaClip.UnfinishedJobs")).0 as usize, seen);
            }
            DestroyWindow(window).unwrap();
        }
    }

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn a_recorder_that_stops_in_a_game_is_told_once() {
        let mut notice = StoppedNotice::default();
        let start = Instant::now();
        let status = stopped("no_frames");
        assert_eq!(notice.due(&status, start), None, "it may be over in a moment");
        assert_eq!(
            notice.due(&status, start + 2 * SECOND),
            Some(("Not recording".into(), "No pictures are arriving.".into()))
        );
        assert_eq!(notice.due(&status, start + 4 * SECOND), None);
        assert_eq!(notice.due(&status, start + 599 * SECOND), None);
        assert!(notice.due(&status, start + 603 * SECOND).is_some(), "it is still not recording");
        assert!(notice.due(&stopped("clips_folder_away"), start + 605 * SECOND).is_some());
    }

    #[test]
    fn a_short_stop_is_not_worth_a_balloon() {
        let mut notice = StoppedNotice::default();
        let start = Instant::now();
        let mut fine = stopped("no_frames");
        fine.health.lamp = Lamp::Recording;
        for round in 0..5 {
            let at = start + round * 4 * SECOND;
            assert_eq!(notice.due(&stopped("no_frames"), at), None);
            assert_eq!(notice.due(&fine, at + 2 * SECOND), None);
        }
    }

    #[test]
    fn without_a_game_the_light_says_enough() {
        let mut notice = StoppedNotice::default();
        let start = Instant::now();
        let mut idle = stopped("clips_folder_away");
        idle.active_game = None;
        assert_eq!(notice.due(&idle, start), None);
        assert_eq!(notice.due(&idle, start + 5 * SECOND), None);
        let mut missing = stopped("no_microphone");
        missing.health.lamp = Lamp::Missing;
        assert_eq!(notice.due(&missing, start + 7 * SECOND), None);
        assert_eq!(notice.due(&missing, start + 9 * SECOND), None);
    }

    #[test]
    fn a_running_clock_does_not_bother_the_taskbar() {
        assert!(same_but_for_digits("recording 12:40, last 2:00 ready", "recording 12:42, last 2:00 ready"));
        assert!(!same_but_for_digits("last 2:00 ready", "last 2:00 ready, without your voice"));
    }

    #[test]
    fn a_text_that_is_too_long_ends_in_dots_and_a_zero() {
        let mut field = [7u16; 8];
        write_wide_fixed(&mut field, "0123456789");
        assert_eq!(String::from_utf16_lossy(&field), "012345…\0");
        write_wide_fixed(&mut field, "abc");
        assert_eq!(String::from_utf16_lossy(&field), "abc\0\0\0\0\0");
    }
}
