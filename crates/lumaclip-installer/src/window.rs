//! The window of setup and uninstaller: dark, plain Win32.

use crate::computer::ThisComputer;
use crate::files::holds_lumaclip;
use crate::folders::{install_dir_from_text, normalize_install_dir};
use crate::make_way::{Answer, Busy, CalledOff, Front};
use crate::*;
use std::cell::Cell;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use windows::Win32::Foundation::{BOOL, COLORREF, HINSTANCE, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, GetStockObject, InvalidateRect, RoundRect, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DRAW_TEXT_FORMAT, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE,
    FW_BOLD, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, HPEN, NULL_BRUSH, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryExW};
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::UI::Controls::{
    ShowScrollBar, CDDS_POSTPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NOTIFYPOSTPAINT,
    EM_POSFROMCHAR, EM_SETMARGINS, NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetActiveWindow, GetFocus, IsWindowEnabled, SetFocus,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW,
    GetClientRect, GetDlgCtrlID, GetDlgItem, GetMessageW, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, IsChild, IsDialogMessageW, LoadCursorW, LoadImageW,
    PostMessageW, PostQuitMessage, RegisterClassW, SendMessageW, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, SystemParametersInfoW, TranslateMessage, BM_GETCHECK, BM_SETCHECK,
    BN_CLICKED, BN_DOUBLECLICKED, BS_AUTOCHECKBOX, BS_OWNERDRAW, CS_HREDRAW, CS_VREDRAW,
    DLGC_HASSETSEL, DLGC_WANTARROWS, DLGC_WANTCHARS, EC_LEFTMARGIN, EC_RIGHTMARGIN, ES_AUTOHSCROLL,
    ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA, GWLP_WNDPROC, HICON, HMENU, HWND_TOP,
    ICON_BIG, ICON_SMALL, IDCANCEL, IDC_ARROW, IDOK, IMAGE_ICON, LR_DEFAULTCOLOR, MSG, SB_VERT,
    SM_CXICON, SM_CXSCREEN, SM_CXSMICON, SM_CYSCREEN, SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_HIDE, SW_SHOW, WA_INACTIVE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_APP,
    WM_CHANGEUISTATE, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC,
    WM_DESTROY, WM_DRAWITEM, WM_ENDSESSION, WM_ERASEBKGND, WM_GETDLGCODE, WM_NOTIFY, WM_PAINT,
    WM_QUERYENDSESSION, WM_SETFOCUS, WM_SETFONT, WM_SETICON, WM_USER, WNDCLASSW, WNDPROC, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_OVERLAPPED,
    WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

/// Number of the icon in the resources of this program (see build.rs).
const ICON_RESOURCE: usize = 1;

const BST_CHECKED_VAL: isize = 1;
const ODS_SELECTED_FLAG: u32 = 0x0001;
const ODS_DISABLED_FLAG: u32 = 0x0004;
const ODS_FOCUS_FLAG: u32 = 0x0010;
/// How the keyboard handling of dialogs asks which button Enter presses.
const DM_GETDEFID: u32 = WM_USER;
const DC_HASDEFID: isize = 0x534B;

#[repr(C)]
#[allow(non_snake_case, dead_code)]
struct DrawItemStruct {
    CtlType: u32,
    CtlID: u32,
    itemID: u32,
    itemAction: u32,
    itemState: u32,
    hwndItem: HWND,
    hDC: HDC,
    rcItem: RECT,
    itemData: usize,
}

// Control ids. The two buttons at the bottom have the ids that Enter and Esc stand for.
const IDC_BTN_PRIMARY: i32 = IDOK.0;
const IDC_BTN_CANCEL: i32 = IDCANCEL.0;
const IDC_EDIT_DIR: i32 = 101;
const IDC_BTN_BROWSE: i32 = 102;
const IDC_CHK_DESKTOP: i32 = 103;
const IDC_CHK_STARTMENU: i32 = 104;
const IDC_CHK_AUTOSTART: i32 = 105;
const IDC_CHK_LAUNCH: i32 = 106;
const IDC_LABEL_DIR: i32 = 107;
const IDC_STATUS: i32 = 108;
const IDC_ABOUT: i32 = 109;

// Custom window messages
const WM_APP_PROGRESS: u32 = WM_APP + 10;
const WM_APP_DONE: u32 = WM_APP + 11;

// DaVinci Dark Palette
const COLOR_BG: COLORREF = COLORREF(0x000F0C0B); // #0B0C0F
const COLOR_SURFACE: COLORREF = COLORREF(0x001C1613); // #13161C
const COLOR_SURFACE_ALT: COLORREF = COLORREF(0x00241D18); // #181D24
const COLOR_BORDER: COLORREF = COLORREF(0x00362A24); // #242A36
const COLOR_ACCENT: COLORREF = COLORREF(0x00F8BD38); // #38BDF8
const COLOR_ACCENT_PRESSED: COLORREF = COLORREF(0x00E09A1F); // #1F9AE0
const COLOR_TEXT_PRIMARY: COLORREF = COLORREF(0x00F6F4F3); // #F3F4F6
const COLOR_TEXT_SUBTLE: COLORREF = COLORREF(0x00AFA39C); // #9CA3AF
const COLOR_DARK_BTN_TEXT: COLORREF = COLORREF(0x000F0C0B); // #0B0C0F
const COLOR_SUCCESS: COLORREF = COLORREF(0x0099D334); // #34D399
const COLOR_DANGER: COLORREF = COLORREF(0x007171F8); // #F87171

/// What the window is for.
pub(crate) enum Task {
    Install { cfg: InstallConfig, is_update: bool, bytes: u64 },
    Uninstall { dir: PathBuf },
}

impl Task {
    fn verb(&self) -> &'static str {
        match self {
            Task::Install { is_update: false, .. } => "Install",
            Task::Install { is_update: true, .. } => "Update",
            Task::Uninstall { .. } => "Uninstall",
        }
    }

    /// What it does and what becomes of the things the user has, with a name for that.
    fn about(&self) -> (&'static str, String) {
        match self {
            Task::Install { is_update, bytes, .. } => {
                let size = (bytes / 1_048_576).max(1);
                let stays = if *is_update { "\nYour clips and settings stay as they are." } else { "" };
                let text = format!("LumaClip and FFmpeg, which it exports clips with. About {size} MB.{stays}");
                ("What is installed", text)
            }
            Task::Uninstall { .. } => (
                "What is removed and what stays",
                "Removes LumaClip, its shortcuts and the replay buffer with the last minutes of your game.\nYour clips, settings and Library stay on this PC.".into(),
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Nothing is going on yet, or the last try failed.
    Ready,
    Working,
    /// Something is in the way, and the user can wait, stop it or give up.
    InTheWay(Busy),
    Done,
}

/// What a button says and whether it can be pressed.
type Button = (&'static str, bool);

impl Phase {
    /// The right button, which does the thing, and the left one, which does not.
    fn buttons(self, verb: &'static str) -> (Button, Button) {
        match self {
            Phase::Ready => ((verb, true), ("Cancel", true)),
            Phase::Working => ((verb, false), ("Cancel", false)),
            Phase::InTheWay(Busy::Exporting) => (("Stop it now", true), ("Cancel", true)),
            Phase::InTheWay(Busy::Saving) => (("Close it now", true), ("Cancel", true)),
            Phase::Done => (("Finish", true), ("", false)),
        }
    }

    /// The button that Enter stands for. Where something could be lost, it is the harmless one.
    fn first_button(self) -> i32 {
        match self {
            Phase::InTheWay(_) => IDC_BTN_CANCEL,
            _ => IDC_BTN_PRIMARY,
        }
    }
}

/// Enter presses the button that has the keyboard, and [`Phase::first_button`] from everywhere
/// else (a text, the folder box, a tick).
fn button_for_enter(focused: i32, phase: Phase) -> i32 {
    match focused {
        IDC_BTN_PRIMARY | IDC_BTN_CANCEL | IDC_BTN_BROWSE => focused,
        _ => phase.first_button(),
    }
}

/// What the thread that does the work and the window tell each other.
#[derive(Default)]
struct Shared {
    percent: u32,
    text: String,
    /// The folder that is really used, once it is worked out.
    folder: Option<PathBuf>,
    in_the_way: Option<Busy>,
    /// The user's answer, with the question it was given to.
    answer: Option<(Busy, Answer)>,
    /// The old files are out and the new ones not all in.
    swapping: bool,
    result: Option<Result<Vec<String>>>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tells the window what is going on, from the thread that does the work.
struct WindowFront {
    hwnd: usize,
    shared: Arc<Mutex<Shared>>,
}

impl WindowFront {
    fn post(&self, message: u32) {
        unsafe {
            let _ = PostMessageW(HWND(self.hwnd as *mut c_void), message, WPARAM(0), LPARAM(0));
        }
    }
}

impl Front for WindowFront {
    fn progress(&mut self, percent: u32, text: &str) {
        let mut shared = lock(&self.shared);
        shared.percent = percent;
        shared.text = text.to_string();
        shared.in_the_way = None;
        shared.answer = None;
        drop(shared);
        self.post(WM_APP_PROGRESS);
    }

    fn busy(&mut self, what: Busy, _waited: Duration) -> Answer {
        let mut shared = lock(&self.shared);
        // An answer to another question does not count.
        if let Some((_, answer)) = shared.answer.take().filter(|(question, _)| *question == what) {
            return answer;
        }
        let is_news = shared.in_the_way != Some(what);
        shared.in_the_way = Some(what);
        drop(shared);
        if is_news {
            self.post(WM_APP_PROGRESS);
        }
        Answer::Wait
    }

    fn swapping(&mut self, now: bool) {
        lock(&self.shared).swapping = now;
    }
}

/// Where things are, from the top, in pixels at 100 %.
struct Layout {
    card_bottom: i32,
    folder: i32,
    ticks: i32,
    bar: i32,
    buttons: i32,
    height: i32,
}

const WIDTH: i32 = 560;
const MARGIN: i32 = 24;
const INNER: i32 = WIDTH - 2 * MARGIN;
const CARD_TOP: i32 = 78;
const LAYOUT_INSTALL: Layout =
    Layout { card_bottom: 134, folder: 146, ticks: 206, bar: 326, buttons: 468, height: 530 };
const LAYOUT_UNINSTALL: Layout =
    Layout { card_bottom: 152, folder: 164, ticks: 0, bar: 230, buttons: 388, height: 450 };

struct Window {
    hwnd: HWND,
    task: Task,
    own_exe: PathBuf,
    user: UserFolders,
    layout: &'static Layout,
    dpi: i32,
    phase: Cell<Phase>,
    percent: Cell<u32>,
    failed: Cell<bool>,
    /// The control that had the keyboard when the user went to another window.
    last_focus: Cell<HWND>,
    shared: Arc<Mutex<Shared>>,

    icons: [HICON; 2],
    brush_bg: HBRUSH,
    brush_surface: HBRUSH,
    pen_border: HPEN,
    font_title: HFONT,
    font_bold: HFONT,
    font_body: HFONT,
    font_small: HFONT,
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            for icon in self.icons {
                let _ = DestroyIcon(icon);
            }
            let _ = DeleteObject(self.brush_bg);
            let _ = DeleteObject(self.brush_surface);
            let _ = DeleteObject(self.pen_border);
            for font in [self.font_title, self.font_bold, self.font_body, self.font_small] {
                let _ = DeleteObject(font);
            }
        }
    }
}

impl Window {
    /// Makes the window with everything in it, without showing it.
    fn create(task: Task, own_exe: PathBuf, user: UserFolders) -> Result<Box<Self>> {
        unsafe {
            let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
            let class_name = w!("LumaClipInstallerWindowClass");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinst,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let is_install = matches!(task, Task::Install { .. });
            let name = if is_install { "Setup" } else { "Uninstaller" };
            let title = to_wide(&format!("LumaClip {APP_VERSION} {name}"));
            let hwnd = CreateWindowExW(
                WS_EX_APPWINDOW,
                class_name,
                PCWSTR(title.as_ptr()),
                WINDOW_LOOK,
                100,
                100,
                WIDTH,
                500,
                None,
                None,
                hinst,
                None,
            )?;
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            let font = |px: i32, weight: u32| make_font((px * dpi + 48) / 96, weight);
            let window = Box::new(Window {
                hwnd,
                task,
                own_exe,
                user,
                layout: if is_install { &LAYOUT_INSTALL } else { &LAYOUT_UNINSTALL },
                dpi,
                phase: Cell::new(Phase::Ready),
                percent: Cell::new(0),
                failed: Cell::new(false),
                last_focus: Cell::new(HWND::default()),
                shared: Arc::default(),
                icons: [SM_CXICON, SM_CXSMICON]
                    .map(|size| load_icon(hinst, GetSystemMetricsForDpi(size, dpi as u32))),
                brush_bg: CreateSolidBrush(COLOR_BG),
                brush_surface: CreateSolidBrush(COLOR_SURFACE),
                pen_border: CreatePen(PS_SOLID, 1, COLOR_BORDER),
                font_title: font(22, FW_BOLD.0),
                font_bold: font(13, FW_SEMIBOLD.0),
                font_body: font(13, FW_NORMAL.0),
                font_small: font(12, FW_NORMAL.0),
            });
            enable_immersive_dark_titlebar(hwnd);
            for (which, icon) in [ICON_BIG, ICON_SMALL].into_iter().zip(window.icons) {
                SendMessageW(hwnd, WM_SETICON, WPARAM(which as usize), LPARAM(icon.0 as isize));
            }
            window.add_controls(hinst);
            window.center();
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*window as *const Window as isize);
            window.refresh();
            Ok(window)
        }
    }

    fn scale(&self, px: i32) -> i32 {
        (px * self.dpi + 48) / 96
    }

    fn rect(&self, x: i32, y: i32, w: i32, h: i32) -> RECT {
        RECT {
            left: self.scale(x),
            top: self.scale(y),
            right: self.scale(x + w),
            bottom: self.scale(y + h),
        }
    }

    /// The order here is the order of Tab, and a label names the control after it for screen
    /// readers. A screen reader reads out what gets the keyboard, and finds nothing that is only
    /// painted. So whatever has to be read is in a text box.
    fn add_controls(&self, hinst: HINSTANCE) {
        let add = |class: PCWSTR, text: &str, style: u32, at: RECT, id: i32, font: HFONT| unsafe {
            let w_text = to_wide(text);
            let control = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR(w_text.as_ptr()),
                WINDOW_STYLE(style) | WS_CHILD | WS_VISIBLE,
                at.left,
                at.top,
                at.right - at.left,
                at.bottom - at.top,
                self.hwnd,
                HMENU(id as isize as *mut c_void),
                hinst,
                None,
            )
            .unwrap_or_default();
            SendMessageW(control, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            control
        };
        let (label, edit, button) = (w!("STATIC"), w!("EDIT"), w!("BUTTON"));
        let push_button = WS_TABSTOP.0 | BS_OWNERDRAW as u32;
        let edit_box = WS_TABSTOP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32;
        let text_box = |name: &str, text: &str, at: RECT, id: i32| unsafe {
            // Everybody else sees what it is, so the label has no size.
            add(label, name, 0, RECT::default(), 0, self.font_small);
            let style = WS_TABSTOP.0 | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32;
            let control = add(edit, &text.replace('\n', "\r\n"), style, at, id, self.font_small);
            // No space to the left and right, so that it is in line with the rest.
            let sides = WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize);
            SendMessageW(control, EM_SETMARGINS, sides, LPARAM(0));
            SetWindowLongPtrW(control, GWLP_USERDATA, GetWindowLongPtrW(control, GWLP_WNDPROC));
            SetWindowLongPtrW(control, GWLP_WNDPROC, text_box_proc as *const () as isize);
        };
        let folder = self.layout.folder;

        let (name, text) = self.task.about();
        let card_height = self.layout.card_bottom - CARD_TOP;
        let in_card = self.rect(MARGIN + 14, CARD_TOP + 11, INNER - 28, card_height - 16);
        text_box(name, &text, in_card, IDC_ABOUT);
        match &self.task {
            Task::Install { cfg, .. } => {
                let dir = cfg.install_dir.to_string_lossy();
                add(label, "Folder", 0, self.rect(MARGIN, folder, INNER, 18), IDC_LABEL_DIR, self.font_bold);
                add(edit, &dir, edit_box, self.rect(MARGIN, folder + 23, INNER - 106, 24), IDC_EDIT_DIR, self.font_body);
                add(button, "Browse...", push_button, self.rect(WIDTH - MARGIN - 96, folder + 20, 96, 30), IDC_BTN_BROWSE, self.font_body);
                let ticks = [
                    (IDC_CHK_DESKTOP, "Put a shortcut on the desktop", cfg.create_desktop_shortcut),
                    (IDC_CHK_STARTMENU, "Put LumaClip in the Start menu", cfg.create_start_menu_shortcuts),
                    (IDC_CHK_AUTOSTART, "Start LumaClip with Windows, next to the clock", cfg.autostart_app),
                    (IDC_CHK_LAUNCH, "Start LumaClip when setup is done", cfg.launch_app),
                ];
                for (i, (id, text, ticked)) in ticks.into_iter().enumerate() {
                    let at = self.rect(MARGIN, self.layout.ticks + i as i32 * 28, INNER, 24);
                    let tick = add(button, text, WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32, at, id, self.font_body);
                    if ticked {
                        unsafe {
                            SendMessageW(tick, BM_SETCHECK, WPARAM(BST_CHECKED_VAL as usize), LPARAM(0));
                        }
                    }
                }
            }
            Task::Uninstall { dir } => {
                let style = WS_TABSTOP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32 | ES_READONLY as u32;
                add(label, "Installed in", 0, self.rect(MARGIN, folder, INNER, 18), IDC_LABEL_DIR, self.font_bold);
                add(edit, &dir.to_string_lossy(), style, self.rect(MARGIN, folder + 23, INNER, 24), IDC_EDIT_DIR, self.font_body);
            }
        }
        let below_bar = self.layout.bar + 20;
        let status = self.rect(MARGIN, below_bar, INNER, self.layout.buttons - 18 - below_bar);
        text_box("Status", "", status, IDC_STATUS);
        self.say("");
        let y = self.layout.buttons;
        add(button, "", push_button, self.rect(WIDTH - MARGIN - 268, y, 100, 38), IDC_BTN_CANCEL, self.font_body);
        add(button, "", push_button, self.rect(WIDTH - MARGIN - 156, y, 156, 38), IDC_BTN_PRIMARY, self.font_bold);
        // Windows hides the outline of a ticked box that has the keyboard until a key is
        // pressed. Show it from the start.
        const UIS_CLEAR: usize = 2;
        const UISF_HIDEFOCUS: usize = 1;
        unsafe {
            SendMessageW(self.hwnd, WM_CHANGEUISTATE, WPARAM(UISF_HIDEFOCUS << 16 | UIS_CLEAR), LPARAM(0));
        }
    }

    /// Gives the window its size and puts it in the middle of the screen.
    fn center(&self) {
        let mut rc = self.rect(0, 0, WIDTH, self.layout.height);
        unsafe {
            let _ = AdjustWindowRectExForDpi(&mut rc, WINDOW_LOOK, false, WS_EX_APPWINDOW, self.dpi as u32);
            let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
            let mut work = RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
            };
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut work as *mut RECT as *mut c_void),
                Default::default(),
            );
            let x = work.left + (work.right - work.left - w) / 2;
            let y = work.top + ((work.bottom - work.top - h) / 2).max(0);
            let _ = SetWindowPos(self.hwnd, HWND_TOP, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    fn control(&self, id: i32) -> HWND {
        unsafe { GetDlgItem(self.hwnd, id).unwrap_or_default() }
    }

    fn set_text(&self, id: i32, text: &str) {
        let w_text = to_wide(text);
        unsafe {
            let _ = SetWindowTextW(self.control(id), PCWSTR(w_text.as_ptr()));
        }
    }

    fn set_enabled(&self, id: i32, enabled: bool) {
        unsafe {
            let _ = EnableWindow(self.control(id), BOOL::from(enabled));
        }
    }

    fn is_ticked(&self, id: i32) -> bool {
        unsafe {
            SendMessageW(self.control(id), BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == BST_CHECKED_VAL
        }
    }

    fn say(&self, text: &str) {
        let status = self.control(IDC_STATUS);
        unsafe {
            let _ = ShowScrollBar(status, SB_VERT, false);
            // The control breaks lines at \r\n only.
            self.set_text(IDC_STATUS, &text.replace('\n', "\r\n"));
            // Tab does not stop where there is nothing to read.
            self.set_enabled(IDC_STATUS, !text.is_empty());
            // The notes at the end can be longer than the place for them.
            if !self.fits(status) {
                let _ = ShowScrollBar(status, SB_VERT, true);
            }
        }
    }

    /// Whether all of the text in a box can be seen.
    fn fits(&self, text_box: HWND) -> bool {
        let mut place = RECT::default();
        let last_line = unsafe {
            let _ = GetClientRect(text_box, &mut place);
            let last = GetWindowTextLengthW(text_box).max(1) as usize - 1;
            SendMessageW(text_box, EM_POSFROMCHAR, WPARAM(last), LPARAM(0)).0 >> 16
        };
        last_line as i16 as i32 + self.scale(16) <= place.bottom
    }

    /// What gets the keyboard. A screen reader reads it out then, so where there is something to
    /// read it is that, and else the button.
    fn first_control(&self) -> HWND {
        let status = self.control(IDC_STATUS);
        let has_news = unsafe { GetWindowTextLengthW(status) } > 0;
        match (self.phase.get(), &self.task) {
            (Phase::Working, _) => self.hwnd, // the text changes too fast for reading along
            _ if has_news => status,
            (_, Task::Install { .. }) => self.control(IDC_BTN_PRIMARY),
            (_, Task::Uninstall { .. }) => self.control(IDC_ABOUT),
        }
    }

    fn enter(&self, phase: Phase) {
        if self.phase.replace(phase) != phase {
            self.refresh();
        }
    }

    /// Makes the controls fit the phase.
    fn refresh(&self) {
        let phase = self.phase.get();
        for id in [
            IDC_EDIT_DIR,
            IDC_BTN_BROWSE,
            IDC_CHK_DESKTOP,
            IDC_CHK_STARTMENU,
            IDC_CHK_AUTOSTART,
            IDC_CHK_LAUNCH,
        ] {
            self.set_enabled(id, phase == Phase::Ready);
        }
        let (primary, cancel) = phase.buttons(self.task.verb());
        self.set_text(IDC_BTN_PRIMARY, primary.0);
        self.set_enabled(IDC_BTN_PRIMARY, primary.1);
        self.set_text(IDC_BTN_CANCEL, cancel.0);
        // When everything is done there is nothing to cancel. The button only goes out of
        // sight, since Esc does nothing when it is disabled.
        self.set_enabled(IDC_BTN_CANCEL, cancel.1 || phase == Phase::Done);
        unsafe {
            let show = if phase == Phase::Done { SW_HIDE } else { SW_SHOW };
            let _ = ShowWindow(self.control(IDC_BTN_CANCEL), show);
            let _ = InvalidateRect(self.hwnd, None, false);
            // Its colour changes with the phase.
            let _ = InvalidateRect(self.control(IDC_STATUS), None, true);
        }
        self.focus(self.first_control());
    }

    /// Gives a control the keyboard. While the user is in another window it is only noted.
    fn focus(&self, control: HWND) {
        self.last_focus.set(control);
        unsafe {
            if GetActiveWindow() == self.hwnd {
                let _ = SetFocus(control);
            }
        }
    }

    fn show_percent(&self, percent: u32) {
        self.percent.set(percent);
        let bar = self.bar();
        unsafe {
            let _ = InvalidateRect(self.hwnd, Some(&bar), false);
        }
    }

    fn bar(&self) -> RECT {
        self.rect(MARGIN, self.layout.bar, INNER, 12)
    }

    fn primary_pressed(&self) {
        match self.phase.get() {
            Phase::Ready => self.start(),
            Phase::InTheWay(what) => self.answer(what, Answer::StopIt),
            Phase::Done => unsafe { PostQuitMessage(0) },
            Phase::Working => {}
        }
    }

    /// The left button, Esc and the X of the window.
    fn cancel_pressed(&self) {
        match self.phase.get() {
            Phase::Ready | Phase::Done => unsafe { PostQuitMessage(0) },
            Phase::InTheWay(what) => self.answer(what, Answer::Cancel),
            Phase::Working => {}
        }
    }

    fn answer(&self, question: Busy, answer: Answer) {
        let mut shared = lock(&self.shared);
        shared.answer = Some((question, answer));
        shared.in_the_way = None;
        drop(shared);
        self.enter(Phase::Working);
    }

    /// Starts the work on a thread of its own, also looking at the folder: one on a network
    /// drive that is gone can take a minute.
    fn start(&self) {
        self.failed.set(false);
        self.show_percent(1);
        self.say("");
        self.enter(Phase::Working);

        let mut front = WindowFront { hwnd: self.hwnd.0 as usize, shared: self.shared.clone() };
        let (own_exe, user) = (self.own_exe.clone(), self.user.clone());
        let work: Box<dyn FnOnce(&mut WindowFront) -> Result<Vec<String>> + Send> = match &self.task {
            Task::Install { cfg, .. } => {
                let mut cfg = InstallConfig {
                    install_dir: install_dir_from_text(&window_text(self.control(IDC_EDIT_DIR))),
                    create_desktop_shortcut: self.is_ticked(IDC_CHK_DESKTOP),
                    create_start_menu_shortcuts: self.is_ticked(IDC_CHK_STARTMENU),
                    autostart_app: self.is_ticked(IDC_CHK_AUTOSTART),
                    launch_app: self.is_ticked(IDC_CHK_LAUNCH),
                    portable_test: cfg.portable_test,
                };
                Box::new(move |front| {
                    if !cfg.install_dir.as_os_str().is_empty() {
                        // A folder that holds other things gets a LumaClip subfolder. The box
                        // shows the folder that is really used.
                        cfg.install_dir = normalize_install_dir(&cfg.install_dir)?;
                        lock(&front.shared).folder = Some(cfg.install_dir.clone());
                    }
                    perform_install(&cfg, &own_exe, &user, &ThisComputer, front)
                })
            }
            Task::Uninstall { dir } => {
                let dir = dir.clone();
                Box::new(move |front| {
                    perform_uninstall(&dir, Some(&own_exe), &user, &ThisComputer, front)
                })
            }
        };
        std::thread::spawn(move || {
            let result = work(&mut front);
            lock(&front.shared).result = Some(result);
            front.post(WM_APP_DONE);
        });
    }

    /// Waits for the second in which files are being swapped. None are swapped after that for as
    /// long as the answer is kept.
    fn after_swapping(&self) -> MutexGuard<'_, Shared> {
        loop {
            let shared = lock(&self.shared);
            if !shared.swapping {
                return shared;
            }
            drop(shared);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn on_progress(&self) {
        let mut shared = lock(&self.shared);
        let folder = shared.folder.take();
        let (percent, text, in_the_way) = (shared.percent, shared.text.clone(), shared.in_the_way);
        drop(shared);
        if let Some(folder) = folder {
            self.set_text(IDC_EDIT_DIR, &folder.to_string_lossy());
        }
        self.show_percent(percent);
        match in_the_way {
            None => {
                self.say(&text);
                self.enter(Phase::Working);
            }
            Some(what) => {
                self.say(match what {
                    Busy::Exporting => {
                        "LumaClip is still making copies or posting.\nThis goes on when it is done. If you stop it now, the unfinished ones are lost. Your clips stay."
                    }
                    Busy::Saving => {
                        "LumaClip is still saving.\nThis goes on when it is done. If you close it now, what it is saving can be lost."
                    }
                });
                self.enter(Phase::InTheWay(what));
            }
        }
    }

    fn on_done(&self) {
        let result = lock(&self.shared).result.take();
        match result {
            Some(Ok(notes)) => {
                let is_install = matches!(self.task, Task::Install { .. });
                let mut text = String::from(if is_install {
                    "LumaClip is installed."
                } else {
                    "LumaClip is removed. Your clips, settings and Library are still there."
                });
                for note in notes {
                    text.push('\n');
                    text.push_str(&note);
                }
                self.say(&text);
                self.show_percent(100);
                self.enter(Phase::Done);
            }
            Some(Err(e)) => {
                let failed = !e.is::<CalledOff>();
                let reason = format!("{e:#}");
                self.failed.set(failed);
                self.show_percent(if failed { 100 } else { 0 });
                self.say(&reason);
                self.enter(Phase::Ready);
                if failed {
                    let flags = MB_OK.0 | MB_ICONERROR.0;
                    show_message_box(Some(self.hwnd), "LumaClip Setup", &reason, flags);
                }
            }
            None => {}
        }
    }

    fn browse(&self) {
        if let Some(chosen) = pick_install_folder_dialog(self.hwnd) {
            let named_lumaclip = chosen
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(APP_NAME));
            let dir = if named_lumaclip || holds_lumaclip(&chosen) {
                chosen
            } else {
                chosen.join(APP_NAME)
            };
            self.set_text(IDC_EDIT_DIR, &dir.to_string_lossy());
        }
    }

    fn paint(&self, hdc: HDC) {
        unsafe {
            let mut client = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut client);
            FillRect(hdc, &client, self.brush_bg);
            SetBkMode(hdc, TRANSPARENT);
            fill(hdc, RECT { bottom: self.scale(3), ..client }, COLOR_ACCENT);

            let title = format!("{} LumaClip {APP_VERSION}", self.task.verb());
            let line = DT_LEFT | DT_SINGLELINE;
            draw_text(hdc, &title, self.rect(MARGIN, 18, INNER, 30), self.font_title, COLOR_TEXT_PRIMARY, line);
            draw_text(hdc, TAGLINE, self.rect(MARGIN, 49, INNER, 20), self.font_body, COLOR_ACCENT, line);

            let card_height = self.layout.card_bottom - CARD_TOP;
            self.draw_box(hdc, self.rect(MARGIN, CARD_TOP, INNER, card_height), 10);

            let bar = self.bar();
            self.draw_box(hdc, bar, 6);
            let width = (bar.right - bar.left - 2) * self.percent.get().min(100) as i32 / 100;
            if width > 2 {
                let color = match (self.failed.get(), self.phase.get()) {
                    (true, _) => COLOR_DANGER,
                    (false, Phase::Done) => COLOR_SUCCESS,
                    (false, _) => COLOR_ACCENT,
                };
                let done = RECT {
                    left: bar.left + 1,
                    top: bar.top + 1,
                    right: bar.left + 1 + width,
                    bottom: bar.bottom - 1,
                };
                fill(hdc, done, color);
            }
            fill(hdc, self.rect(MARGIN, self.layout.buttons - 14, INNER, 1), COLOR_BORDER);
        }
    }

    fn draw_box(&self, hdc: HDC, rc: RECT, radius: i32) {
        unsafe {
            let old_brush = SelectObject(hdc, self.brush_surface);
            let old_pen = SelectObject(hdc, self.pen_border);
            let radius = self.scale(radius);
            let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
        }
    }

    fn draw_button(&self, item: &DrawItemStruct) {
        let is_primary = item.CtlID as i32 == IDC_BTN_PRIMARY;
        let is_disabled = item.itemState & ODS_DISABLED_FLAG != 0;
        let is_pressed = item.itemState & ODS_SELECTED_FLAG != 0;
        let (fill_color, border_color, text_color) = match (is_primary, is_disabled, is_pressed) {
            (true, true, _) => (COLOR_SURFACE_ALT, COLOR_BORDER, COLOR_TEXT_SUBTLE),
            (true, false, true) => (COLOR_ACCENT_PRESSED, COLOR_ACCENT_PRESSED, COLOR_DARK_BTN_TEXT),
            (true, false, false) => (COLOR_ACCENT, COLOR_ACCENT, COLOR_DARK_BTN_TEXT),
            (false, true, _) => (COLOR_BG, COLOR_BORDER, COLOR_TEXT_SUBTLE),
            (false, false, true) => (COLOR_SURFACE_ALT, COLOR_ACCENT, COLOR_TEXT_PRIMARY),
            (false, false, false) => (COLOR_SURFACE, COLOR_BORDER, COLOR_TEXT_PRIMARY),
        };
        let (hdc, rc) = (item.hDC, item.rcItem);
        unsafe {
            FillRect(hdc, &rc, self.brush_bg);
            let brush = CreateSolidBrush(fill_color);
            let pen = CreatePen(PS_SOLID, 1, border_color);
            let old_brush = SelectObject(hdc, brush);
            let old_pen = SelectObject(hdc, pen);
            let radius = self.scale(8);
            let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
            if item.itemState & ODS_FOCUS_FLAG != 0 {
                let outline = CreatePen(PS_SOLID, self.scale(2), text_color);
                SelectObject(hdc, outline);
                SelectObject(hdc, GetStockObject(NULL_BRUSH));
                let gap = self.scale(4);
                let radius = self.scale(5);
                let _ = RoundRect(
                    hdc,
                    rc.left + gap,
                    rc.top + gap,
                    rc.right - gap + 1,
                    rc.bottom - gap + 1,
                    radius,
                    radius,
                );
                SelectObject(hdc, pen);
                let _ = DeleteObject(outline);
            }
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(brush);
            let _ = DeleteObject(pen);

            SetBkMode(hdc, TRANSPARENT);
            let font = if is_primary { self.font_bold } else { self.font_body };
            let middle = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
            draw_text(hdc, &window_text(item.hwndItem), rc, font, text_color, middle);
        }
    }

    /// Windows writes the text of a tick in black, whatever the background is. So it is written
    /// once more on top.
    fn draw_tick(&self, tick: &NMCUSTOMDRAW) -> u32 {
        let can_be_changed = unsafe { IsWindowEnabled(tick.hdr.hwndFrom) }.as_bool();
        if tick.dwDrawStage == CDDS_PREPAINT && can_be_changed {
            return CDRF_NOTIFYPOSTPAINT;
        }
        if tick.dwDrawStage == CDDS_POSTPAINT {
            let mut rc = tick.rc;
            rc.left += self.scale(16);
            let middle = DT_LEFT | DT_VCENTER | DT_SINGLELINE;
            let text = window_text(tick.hdr.hwndFrom);
            unsafe {
                SetBkMode(tick.hdc, TRANSPARENT);
            }
            draw_text(tick.hdc, &text, rc, self.font_body, COLOR_TEXT_PRIMARY, middle);
        }
        CDRF_DODEFAULT
    }

    /// The colours of labels, ticks and the boxes that can only be read.
    fn color_static(&self, hdc: HDC, control: HWND) -> HBRUSH {
        let id = unsafe { GetDlgCtrlID(control) };
        let color = match (id, self.phase.get()) {
            (IDC_ABOUT, _) => COLOR_TEXT_SUBTLE,
            (IDC_STATUS, _) if self.failed.get() => COLOR_DANGER,
            (IDC_STATUS, Phase::Working) => COLOR_TEXT_SUBTLE,
            _ => COLOR_TEXT_PRIMARY,
        };
        let (behind, brush) = match id {
            IDC_ABOUT => (COLOR_SURFACE, self.brush_surface),
            _ => (COLOR_BG, self.brush_bg),
        };
        unsafe {
            SetTextColor(hdc, color);
            SetBkColor(hdc, behind);
        }
        brush
    }
}

const WINDOW_LOOK: WINDOW_STYLE = WINDOW_STYLE(
    WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_CLIPCHILDREN.0,
);

fn load_icon(hinst: HINSTANCE, px: i32) -> HICON {
    let name = PCWSTR(ICON_RESOURCE as *const u16);
    unsafe {
        LoadImageW(hinst, name, IMAGE_ICON, px, px, LR_DEFAULTCOLOR)
            .map(|icon| HICON(icon.0))
            .unwrap_or_default()
    }
}

fn enable_immersive_dark_titlebar(hwnd: HWND) {
    unsafe {
        // From the system folder only, never from the folder setup runs in.
        if let Ok(dwm) = LoadLibraryExW(w!("dwmapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) {
            if let Some(proc_addr) = GetProcAddress(dwm, windows::core::s!("DwmSetWindowAttribute"))
            {
                type DwmSetWindowAttributeFn =
                    unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
                let func: DwmSetWindowAttributeFn = std::mem::transmute(proc_addr);
                let enabled: i32 = 1;
                // DWMWA_USE_IMMERSIVE_DARK_MODE = 20
                let _ = func(hwnd, 20, &enabled as *const i32 as *const c_void, 4);
            }
        }
    }
}

fn make_font(height_px: i32, weight: u32) -> HFONT {
    unsafe {
        CreateFontW(
            -height_px,
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            w!("Segoe UI"),
        )
    }
}

fn fill(hdc: HDC, rc: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, &rc, brush);
        let _ = DeleteObject(brush);
    }
}

fn draw_text(
    hdc: HDC,
    text: &str,
    mut rc: RECT,
    font: HFONT,
    color: COLORREF,
    format: DRAW_TEXT_FORMAT,
) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let old_font = SelectObject(hdc, font);
        SetTextColor(hdc, color);
        DrawTextW(hdc, &mut wide, &mut rc, format | DT_NOPREFIX);
        SelectObject(hdc, old_font);
    }
}

fn window_text(hwnd: HWND) -> String {
    unsafe {
        let mut buf = vec![0u16; GetWindowTextLengthW(hwnd).max(0) as usize + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..copied.max(0) as usize])
    }
}

fn pick_install_folder_dialog(owner: HWND) -> Option<PathBuf> {
    let _com = ComApartmentGuard::new().ok()?;
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
            .ok()?;
        dialog.SetTitle(w!("Choose a folder for LumaClip")).ok()?;
        dialog.Show(owner).ok()?;
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        path.map(PathBuf::from)
    }
}

/// A text box with several lines keeps Tab, Enter and Esc for itself. In this window they do what
/// they do in a box with one line.
unsafe extern "system" fn text_box_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_GETDLGCODE {
        return LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS | DLGC_HASSETSEL) as isize);
    }
    let of_windows: WNDPROC = std::mem::transmute(GetWindowLongPtrW(hwnd, GWLP_USERDATA));
    CallWindowProcW(of_windows, hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let window = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Window;
    let Some(window) = window.as_ref() else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    match msg {
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let hdc = HDC(wparam.0 as *mut c_void);
            LRESULT(window.color_static(hdc, HWND(lparam.0 as *mut c_void)).0 as isize)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut c_void);
            SetTextColor(hdc, COLOR_TEXT_PRIMARY);
            SetBkColor(hdc, COLOR_SURFACE);
            LRESULT(window.brush_surface.0 as isize)
        }
        WM_DRAWITEM => {
            window.draw_button(&*(lparam.0 as *const DrawItemStruct));
            LRESULT(1)
        }
        WM_NOTIFY => {
            if (*(lparam.0 as *const NMHDR)).code == NM_CUSTOMDRAW {
                return LRESULT(window.draw_tick(&*(lparam.0 as *const NMCUSTOMDRAW)) as isize);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1), // all of it is painted below
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            window.paint(hdc);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        DM_GETDEFID => {
            let button = button_for_enter(GetDlgCtrlID(GetFocus()), window.phase.get());
            LRESULT(DC_HASDEFID << 16 | button as isize)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = (wparam.0 >> 16) as u32 & 0xFFFF;
            if code == BN_CLICKED || code == BN_DOUBLECLICKED {
                match id {
                    IDC_BTN_BROWSE if window.phase.get() == Phase::Ready => window.browse(),
                    IDC_BTN_PRIMARY => window.primary_pressed(),
                    IDC_BTN_CANCEL => window.cancel_pressed(),
                    _ => {}
                }
            }
            LRESULT(0)
        }
        // Windows gives the keyboard to the window itself when the user comes back to it.
        WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
            let focused = GetFocus();
            if IsChild(hwnd, focused).as_bool() {
                window.last_focus.set(focused);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SETFOCUS => {
            let last = window.last_focus.get();
            if last != hwnd && IsWindowEnabled(last).as_bool() {
                let _ = SetFocus(last);
            }
            LRESULT(0)
        }
        WM_APP_PROGRESS => {
            // Work that is done has said its last word already.
            if matches!(window.phase.get(), Phase::Working | Phase::InTheWay(_)) {
                window.on_progress();
            }
            LRESULT(0)
        }
        WM_APP_DONE => {
            window.on_done();
            LRESULT(0)
        }
        WM_CLOSE => {
            window.cancel_pressed();
            LRESULT(0)
        }
        // The user signs out or shuts the PC down. Windows ends setup right after the second
        // message, and in the middle of swapping the files that would leave no LumaClip that
        // starts. So the answer to it waits until they are swapped.
        WM_QUERYENDSESSION => {
            // Windows shows this if it takes more than a few seconds, and goes on waiting.
            let _ = ShutdownBlockReasonCreate(hwnd, w!("Putting LumaClip's files in place"));
            LRESULT(1)
        }
        WM_ENDSESSION if wparam.0 != 0 => {
            let _nothing_begins = window.after_swapping();
            std::process::exit(0)
        }
        WM_ENDSESSION => {
            let _ = ShutdownBlockReasonDestroy(hwnd); // the user stays after all
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub(crate) fn run_gui(task: Task, own_exe: PathBuf, user: UserFolders) -> Result<()> {
    let window = Window::create(task, own_exe, user)?;
    unsafe {
        let _ = ShowWindow(window.hwnd, SW_SHOW);
        window.focus(window.first_control());

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            // Tab, the arrow keys, Enter and Esc.
            if !IsDialogMessageW(window.hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
