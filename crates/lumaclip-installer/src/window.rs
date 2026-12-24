//! The window of setup and uninstaller: dark, plain Win32.

use crate::bundle::parse_appended_bundle;
use crate::folders::{default_install_dir, install_dir_from_text, resolve_uninstall_target_dir};
use crate::install::{perform_install, InstallConfig};
use crate::registration::{autostart_is_registered, read_uninstall_install_location};
use crate::uninstall::perform_uninstall;
use crate::*;
use std::ffi::c_void;
use std::fs;
use std::sync::{Arc, Mutex};
use windows::core::w;
use windows::Win32::Foundation::{BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, FrameRect, InvalidateRect, RoundRect, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DT_CENTER, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, FF_DONTCARE, FW_BOLD, FW_NORMAL,
    FW_SEMIBOLD, HBRUSH, HDC, HFONT, HPEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, CreateWindowExW, DefWindowProcW, DestroyIcon, DispatchMessageW,
    GetClientRect, GetDlgItem, GetMessageW, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, LoadCursorW, PostMessageW, PostQuitMessage,
    RegisterClassW, SendMessageW, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    SystemParametersInfoW, TranslateMessage, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX,
    BS_OWNERDRAW, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, ES_AUTOHSCROLL, GWLP_USERDATA, HICON,
    HMENU, HWND_TOP, ICON_BIG, ICON_SMALL, IDC_ARROW, LR_DEFAULTCOLOR, MSG, SM_CXSCREEN,
    SM_CYSCREEN, SPI_GETWORKAREA, SWP_NOZORDER, SW_SHOW, WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE,
    WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_PAINT,
    WM_SETFONT, WM_SETICON, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_APPWINDOW,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

pub(crate) const PAYLOAD_ICON: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../apps/lumaclip-studio/src-tauri/icons/icon.ico"
));

pub(crate) const BST_CHECKED_VAL: isize = 1;
pub(crate) const ODS_SELECTED_FLAG: u32 = 0x0001;
pub(crate) const ODS_DISABLED_FLAG: u32 = 0x0004;

#[repr(C)]
#[allow(non_snake_case, dead_code)]
pub(crate) struct DrawItemStruct {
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

// Control IDs
pub(crate) const IDC_EDIT_DIR: i32 = 101;
pub(crate) const IDC_BTN_BROWSE: i32 = 102;
pub(crate) const IDC_CHK_DESKTOP: i32 = 103;
pub(crate) const IDC_CHK_STARTMENU: i32 = 104;
pub(crate) const IDC_CHK_AUTOSTART: i32 = 105;
pub(crate) const IDC_CHK_LAUNCH: i32 = 106;
pub(crate) const IDC_BTN_PRIMARY: i32 = 107;
pub(crate) const IDC_BTN_CANCEL: i32 = 108;

// Custom window messages
pub(crate) const WM_APP_PROGRESS: u32 = WM_APP + 10;
pub(crate) const WM_APP_DONE: u32 = WM_APP + 11;

// DaVinci Dark Palette
pub(crate) const COLOR_BG: COLORREF = COLORREF(0x000F0C0B); // #0B0C0F
pub(crate) const COLOR_SURFACE: COLORREF = COLORREF(0x001C1613); // #13161C
pub(crate) const COLOR_SURFACE_ALT: COLORREF = COLORREF(0x00241D18); // #181D24
pub(crate) const COLOR_BORDER: COLORREF = COLORREF(0x00362A24); // #242A36
pub(crate) const COLOR_ACCENT: COLORREF = COLORREF(0x00F8BD38); // #38BDF8
pub(crate) const COLOR_ACCENT_PRESSED: COLORREF = COLORREF(0x00E09A1F); // #1F9AE0
pub(crate) const COLOR_TEXT_PRIMARY: COLORREF = COLORREF(0x00F6F4F3); // #F3F4F6
pub(crate) const COLOR_TEXT_MUTED: COLORREF = COLORREF(0x00AF9CA3); // #A39CAF -> soft slate
pub(crate) const COLOR_TEXT_SUBTLE: COLORREF = COLORREF(0x00AFA39C); // #9CA3AF
pub(crate) const COLOR_DARK_BTN_TEXT: COLORREF = COLORREF(0x000F0C0B); // #0B0C0F
pub(crate) const COLOR_SUCCESS: COLORREF = COLORREF(0x0099D334); // #34D399
pub(crate) const COLOR_DANGER: COLORREF = COLORREF(0x007171F8); // #F87171

pub(crate) fn validate_embedded_payloads() -> Result<()> {
    if PAYLOAD_ICON.len() < 22 {
        bail!("Embedded icon.ico payload is invalid or missing");
    }
    Ok(())
}

// ============================================================================
// Native Dark-Themed Win32 GUI
// ============================================================================

pub(crate) struct ProgressShared {
    pct: u32,
    status: String,
    result: Option<Result<(), String>>,
}

pub(crate) struct WindowState {
    uninstall_mode: bool,
    install_dir: PathBuf,
    dpi: u32,
    in_progress: bool,
    completed: bool,
    progress_pct: u32,
    status_text: String,
    error_state: bool,
    shared: Arc<Mutex<ProgressShared>>,

    hicon: HICON,
    brush_bg: HBRUSH,
    brush_surface: HBRUSH,
    pen_border: HPEN,
    font_title: HFONT,
    font_subtitle: HFONT,
    font_bold: HFONT,
    font_body: HFONT,
    font_small: HFONT,

    progress_rect: RECT,
}

impl WindowState {
    fn scale(&self, px: i32) -> i32 {
        (px * self.dpi as i32 + 48) / 96
    }

    fn set_control_font(&self, hwnd: HWND, id: i32, font: HFONT) {
        unsafe {
            if let Ok(child) = GetDlgItem(hwnd, id) {
                SendMessageW(child, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            }
        }
    }
}

impl Drop for WindowState {
    fn drop(&mut self) {
        unsafe {
            if !self.hicon.is_invalid() && !self.hicon.0.is_null() {
                let _ = DestroyIcon(self.hicon);
            }
            let _ = DeleteObject(self.brush_bg);
            let _ = DeleteObject(self.brush_surface);
            let _ = DeleteObject(self.pen_border);
            let _ = DeleteObject(self.font_title);
            let _ = DeleteObject(self.font_subtitle);
            let _ = DeleteObject(self.font_bold);
            let _ = DeleteObject(self.font_body);
            let _ = DeleteObject(self.font_small);
        }
    }
}

pub(crate) fn load_embedded_icon(desired_px: i32) -> HICON {
    if PAYLOAD_ICON.len() < 22 {
        return HICON::default();
    }
    let count = u16::from_le_bytes([PAYLOAD_ICON[4], PAYLOAD_ICON[5]]) as usize;
    if count == 0 || PAYLOAD_ICON.len() < 6 + count * 16 {
        return HICON::default();
    }

    let mut best_entry: Option<(i32, usize, usize, i32)> = None;
    for i in 0..count {
        let base = 6 + i * 16;
        let w = if PAYLOAD_ICON[base] == 0 {
            256
        } else {
            PAYLOAD_ICON[base] as i32
        };
        let bytes_in_res = u32::from_le_bytes([
            PAYLOAD_ICON[base + 8],
            PAYLOAD_ICON[base + 9],
            PAYLOAD_ICON[base + 10],
            PAYLOAD_ICON[base + 11],
        ]) as usize;
        let offset = u32::from_le_bytes([
            PAYLOAD_ICON[base + 12],
            PAYLOAD_ICON[base + 13],
            PAYLOAD_ICON[base + 14],
            PAYLOAD_ICON[base + 15],
        ]) as usize;
        if offset.checked_add(bytes_in_res).map_or(false, |end| end <= PAYLOAD_ICON.len()) {
            let diff = (w - desired_px).abs();
            if best_entry.map_or(true, |b| diff < b.0) {
                best_entry = Some((diff, offset, bytes_in_res, w));
            }
        }
    }

    if let Some((_, offset, len, size)) = best_entry {
        unsafe {
            if let Ok(icon) = CreateIconFromResourceEx(
                &PAYLOAD_ICON[offset..offset + len],
                true,
                0x00030000,
                size,
                size,
                LR_DEFAULTCOLOR,
            ) {
                return icon;
            }
        }
    }
    HICON::default()
}

pub(crate) fn enable_immersive_dark_titlebar(hwnd: HWND) {
    unsafe {
        if let Ok(dwm) = LoadLibraryW(w!("dwmapi.dll")) {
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

pub(crate) fn make_font(height_px: i32, weight: u32) -> HFONT {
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

pub(crate) fn pick_install_folder_dialog(owner: HWND, current: &Path) -> Option<PathBuf> {
    let _com = ComApartmentGuard::new().ok()?;
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
            .ok()?;
        dialog
            .SetTitle(w!("Select LumaClip Installation Folder"))
            .ok()?;
        let _ = current;
        match dialog.Show(owner) {
            Ok(()) => {
                let item = dialog.GetResult().ok()?;
                let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                let path = pwstr.to_string().ok()?;
                CoTaskMemFree(Some(pwstr.0 as *const _));
                Some(PathBuf::from(path))
            }
            Err(_) => None,
        }
    }
}

pub(crate) fn get_edit_text(hwnd: HWND, id: i32) -> String {
    unsafe {
        let Ok(ctrl) = GetDlgItem(hwnd, id) else {
            return String::new();
        };
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let copied = GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

pub(crate) fn is_checked(hwnd: HWND, id: i32) -> bool {
    unsafe {
        let Ok(ctrl) = GetDlgItem(hwnd, id) else {
            return false;
        };
        SendMessageW(ctrl, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == BST_CHECKED_VAL
    }
}

pub(crate) fn set_control_enabled(hwnd: HWND, id: i32, enabled: bool) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(hwnd, id) {
            let _ = EnableWindow(ctrl, BOOL(if enabled { 1 } else { 0 }));
        }
    }
}

pub(crate) fn set_control_text(hwnd: HWND, id: i32, text: &str) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(hwnd, id) {
            let w_text = to_wide(text);
            let _ = SetWindowTextW(ctrl, PCWSTR(w_text.as_ptr()));
        }
    }
}

pub(crate) fn create_child(
    parent: HWND,
    hinst: HINSTANCE,
    class: PCWSTR,
    text: PCWSTR,
    style: u32,
    ex_style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: i32,
) -> HWND {
    unsafe {
        CreateWindowExW(
            windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(ex_style),
            class,
            text,
            windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(style),
            x,
            y,
            w,
            h,
            parent,
            HMENU(id as isize as *mut c_void),
            hinst,
            None,
        )
        .unwrap_or_default()
    }
}

pub(crate) unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let state_ptr = cs.lpCreateParams as *mut WindowState;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let state = &mut *state_ptr;
        enable_immersive_dark_titlebar(hwnd);

        let dpi = GetDpiForWindow(hwnd);
        if dpi > 0 {
            state.dpi = dpi;
        }

        state.font_title = make_font(state.scale(22), FW_BOLD.0);
        state.font_subtitle = make_font(state.scale(13), FW_NORMAL.0);
        state.font_bold = make_font(state.scale(13), FW_SEMIBOLD.0);
        state.font_body = make_font(state.scale(13), FW_NORMAL.0);
        state.font_small = make_font(state.scale(12), FW_NORMAL.0);

        if !state.hicon.is_invalid() && !state.hicon.0.is_null() {
            SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_BIG as usize), LPARAM(state.hicon.0 as isize));
            SendMessageW(hwnd, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(state.hicon.0 as isize));
        }

        let hinst = GetModuleHandleW(None).unwrap_or_default().into();
        let pad = state.scale(24);
        let win_w = state.scale(560);
        let inner_w = win_w - pad * 2;

        if state.uninstall_mode {
            let dir_str = to_wide(&state.install_dir.to_string_lossy());
            let edit = create_child(
                hwnd,
                hinst,
                w!("EDIT"),
                PCWSTR(dir_str.as_ptr()),
                WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32 | 0x0800, // ES_READONLY
                0,
                pad,
                state.scale(194),
                inner_w,
                state.scale(30),
                IDC_EDIT_DIR,
            );
            SendMessageW(edit, WM_SETFONT, WPARAM(state.font_body.0 as usize), LPARAM(1));

            state.progress_rect = RECT {
                left: pad,
                top: state.scale(262),
                right: pad + inner_w,
                bottom: state.scale(274),
            };

            let btn_w = state.scale(160);
            let cancel_w = state.scale(100);
            let btn_y = state.scale(336);
            create_child(
                hwnd,
                hinst,
                w!("BUTTON"),
                w!("Cancel"),
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32,
                0,
                pad + inner_w - btn_w - cancel_w - state.scale(12),
                btn_y,
                cancel_w,
                state.scale(38),
                IDC_BTN_CANCEL,
            );
            create_child(
                hwnd,
                hinst,
                w!("BUTTON"),
                w!("Uninstall LumaClip"),
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32,
                0,
                pad + inner_w - btn_w,
                btn_y,
                btn_w,
                state.scale(38),
                IDC_BTN_PRIMARY,
            );
        } else {
            let dir_str = to_wide(&state.install_dir.to_string_lossy());
            let browse_w = state.scale(96);
            let gap = state.scale(10);
            create_child(
                hwnd,
                hinst,
                w!("EDIT"),
                PCWSTR(dir_str.as_ptr()),
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32,
                0,
                pad,
                state.scale(200),
                inner_w - browse_w - gap,
                state.scale(30),
                IDC_EDIT_DIR,
            );
            create_child(
                hwnd,
                hinst,
                w!("BUTTON"),
                w!("Browse..."),
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32,
                0,
                pad + inner_w - browse_w,
                state.scale(200),
                browse_w,
                state.scale(30),
                IDC_BTN_BROWSE,
            );

            let chk_h = state.scale(24);
            let chk_y0 = state.scale(246);
            let chk_step = state.scale(28);
            let chk_specs = [
                (IDC_CHK_DESKTOP, w!("Create Desktop Shortcut (LumaClip)")),
                (IDC_CHK_STARTMENU, w!("Create Start Menu Shortcuts")),
                (
                    IDC_CHK_AUTOSTART,
                    w!("Start minimized in tray with Windows (0 MB UI RAM)"),
                ),
                (
                    IDC_CHK_LAUNCH,
                    w!("Launch LumaClip after installation"),
                ),
            ];
            for (idx, (id, label)) in chk_specs.iter().enumerate() {
                let chk = create_child(
                    hwnd,
                    hinst,
                    w!("BUTTON"),
                    *label,
                    WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
                    0,
                    pad,
                    chk_y0 + (idx as i32) * chk_step,
                    inner_w,
                    chk_h,
                    *id,
                );
                // Autostart: an upgrade shows what the user has now, so installing an update
                // does not silently turn it off; a first install leaves it unticked.
                let checked = if *id == IDC_CHK_AUTOSTART {
                    autostart_choice(
                        false,
                        read_uninstall_install_location().is_some(),
                        autostart_is_registered(),
                        false,
                    )
                } else {
                    true
                };
                if checked {
                    SendMessageW(chk, BM_SETCHECK, WPARAM(BST_CHECKED_VAL as usize), LPARAM(0));
                }
                state.set_control_font(hwnd, *id, state.font_body);
            }

            state.set_control_font(hwnd, IDC_EDIT_DIR, state.font_body);

            state.progress_rect = RECT {
                left: pad,
                top: state.scale(378),
                right: pad + inner_w,
                bottom: state.scale(390),
            };

            let btn_w = state.scale(156);
            let cancel_w = state.scale(96);
            let btn_y = state.scale(434);
            create_child(
                hwnd,
                hinst,
                w!("BUTTON"),
                w!("Cancel"),
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32,
                0,
                pad + inner_w - btn_w - cancel_w - state.scale(12),
                btn_y,
                cancel_w,
                state.scale(38),
                IDC_BTN_CANCEL,
            );
            create_child(
                hwnd,
                hinst,
                w!("BUTTON"),
                w!("Install LumaClip"),
                WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32,
                0,
                pad + inner_w - btn_w,
                btn_y,
                btn_w,
                state.scale(38),
                IDC_BTN_PRIMARY,
            );
        }

        // Resize window so client area matches exact design dimensions at active DPI
        let desired_client_h = if state.uninstall_mode {
            state.scale(398)
        } else {
            state.scale(496)
        };
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: win_w,
            bottom: desired_client_h,
        };
        let _ = windows::Win32::UI::WindowsAndMessaging::AdjustWindowRectEx(
            &mut rc,
            windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0,
            ),
            false,
            windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(WS_EX_APPWINDOW.0),
        );
        let full_w = rc.right - rc.left;
        let full_h = rc.bottom - rc.top;

        let mut work = RECT::default();
        let (cx, cy) = if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut RECT as *mut c_void),
            Default::default(),
        )
        .is_ok()
        {
            (
                work.left + ((work.right - work.left - full_w) / 2),
                work.top + ((work.bottom - work.top - full_h) / 2),
            )
        } else {
            (
                (GetSystemMetrics(SM_CXSCREEN) - full_w) / 2,
                (GetSystemMetrics(SM_CYSCREEN) - full_h) / 2,
            )
        };
        let _ = SetWindowPos(hwnd, HWND_TOP, cx, cy, full_w, full_h, SWP_NOZORDER);
        return LRESULT(0);
    }

    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *state_ptr;

    match msg {
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let hdc = HDC(wparam.0 as isize as *mut c_void);
            SetTextColor(hdc, COLOR_TEXT_PRIMARY);
            SetBkColor(hdc, COLOR_BG);
            LRESULT(state.brush_bg.0 as isize)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as isize as *mut c_void);
            SetTextColor(hdc, COLOR_TEXT_PRIMARY);
            SetBkColor(hdc, COLOR_SURFACE);
            LRESULT(state.brush_surface.0 as isize)
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const DrawItemStruct);
            let id = dis.CtlID as i32;
            let hdc = dis.hDC;
            let rc = dis.rcItem;
            let is_primary = id == IDC_BTN_PRIMARY;
            let is_disabled = (dis.itemState & ODS_DISABLED_FLAG) != 0;
            let is_pressed = (dis.itemState & ODS_SELECTED_FLAG) != 0;

            let (fill_color, border_color, text_color) = if is_primary {
                if is_disabled {
                    (COLOR_SURFACE_ALT, COLOR_BORDER, COLOR_TEXT_SUBTLE)
                } else if is_pressed {
                    (COLOR_ACCENT_PRESSED, COLOR_ACCENT_PRESSED, COLOR_DARK_BTN_TEXT)
                } else {
                    (COLOR_ACCENT, COLOR_ACCENT, COLOR_DARK_BTN_TEXT)
                }
            } else if is_disabled {
                (COLOR_BG, COLOR_BORDER, COLOR_TEXT_SUBTLE)
            } else if is_pressed {
                (COLOR_SURFACE_ALT, COLOR_ACCENT, COLOR_TEXT_PRIMARY)
            } else {
                (COLOR_SURFACE, COLOR_BORDER, COLOR_TEXT_PRIMARY)
            };

            let bg_brush = CreateSolidBrush(COLOR_BG);
            FillRect(hdc, &rc, bg_brush);
            let _ = DeleteObject(bg_brush);

            let btn_brush = CreateSolidBrush(fill_color);
            let btn_pen = CreatePen(PS_SOLID, 1, border_color);
            let old_brush = SelectObject(hdc, btn_brush);
            let old_pen = SelectObject(hdc, btn_pen);
            let rad = state.scale(8);
            let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, rad, rad);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(btn_brush);
            let _ = DeleteObject(btn_pen);

            let mut text_buf = [0u16; 128];
            let text_len = GetWindowTextW(dis.hwndItem, &mut text_buf) as usize;
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, text_color);
            let font = if is_primary {
                state.font_bold
            } else {
                state.font_body
            };
            let old_font = SelectObject(hdc, font);
            let mut text_rc = rc;
            DrawTextW(
                hdc,
                &mut text_buf[..text_len],
                &mut text_rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            SelectObject(hdc, old_font);
            LRESULT(1)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut client = RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            FillRect(hdc, &client, state.brush_bg);

            let pad = state.scale(24);
            let inner_w = client.right - pad * 2;
            SetBkMode(hdc, TRANSPARENT);

            // Header badge + Title
            let accent_bar = RECT {
                left: 0,
                top: 0,
                right: client.right,
                bottom: state.scale(3),
            };
            let accent_brush = CreateSolidBrush(COLOR_ACCENT);
            FillRect(hdc, &accent_bar, accent_brush);

            let title_font_old = SelectObject(hdc, state.font_title);
            SetTextColor(hdc, COLOR_TEXT_PRIMARY);
            let mut title_rc = RECT {
                left: pad,
                top: state.scale(20),
                right: pad + inner_w,
                bottom: state.scale(50),
            };
            let mut title_w = to_wide(if state.uninstall_mode {
                "Uninstall LumaClip"
            } else {
                "Install LumaClip"
            });
            title_w.pop();
            DrawTextW(hdc, &mut title_w, &mut title_rc, DT_LEFT | DT_SINGLELINE);

            SelectObject(hdc, state.font_subtitle);
            SetTextColor(hdc, COLOR_ACCENT);
            let mut sub_rc = RECT {
                left: pad,
                top: state.scale(48),
                right: pad + inner_w,
                bottom: state.scale(70),
            };
            let mut sub_w = to_wide(&format!(
                "RTX 40+ AV1 10-bit HDR Replay Recorder & Studio  •  v{APP_VERSION}"
            ));
            sub_w.pop();
            DrawTextW(hdc, &mut sub_w, &mut sub_rc, DT_LEFT | DT_SINGLELINE);

            // Summary Card
            let card_top = state.scale(80);
            let card_bottom = state.scale(160);
            let card_rc = RECT {
                left: pad,
                top: card_top,
                right: pad + inner_w,
                bottom: card_bottom,
            };
            let old_brush = SelectObject(hdc, state.brush_surface);
            let old_pen = SelectObject(hdc, state.pen_border);
            let rad = state.scale(10);
            let _ = RoundRect(
                hdc,
                card_rc.left,
                card_rc.top,
                card_rc.right,
                card_rc.bottom,
                rad,
                rad,
            );
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);

            SelectObject(hdc, state.font_bold);
            SetTextColor(hdc, COLOR_TEXT_PRIMARY);
            let mut card_hdr_rc = RECT {
                left: pad + state.scale(14),
                top: card_top + state.scale(12),
                right: pad + inner_w - state.scale(14),
                bottom: card_top + state.scale(32),
            };
            let install_mb = std::env::current_exe()
                .ok()
                .and_then(|p| parse_appended_bundle(&p).ok())
                .map(|b| b.entries.iter().map(|e| e.uncomp_size).sum::<u64>())
                .or_else(|| {
                    std::env::current_exe()
                        .ok()
                        .and_then(|p| fs::metadata(p).ok())
                        .map(|m| m.len())
                })
                .map(|bytes| ((bytes + 524_288) / 1_048_576).max(1))
                .unwrap_or(50);
            let install_hdr_label = format!("Included Bundle (~{install_mb} MB installed):");
            let mut card_hdr = to_wide(if state.uninstall_mode {
                "This will remove LumaClip from your computer:"
            } else {
                &install_hdr_label
            });
            card_hdr.pop();
            DrawTextW(hdc, &mut card_hdr, &mut card_hdr_rc, DT_LEFT | DT_SINGLELINE);

            SelectObject(hdc, state.font_small);
            SetTextColor(hdc, COLOR_TEXT_SUBTLE);
            let mut card_body_rc = RECT {
                left: pad + state.scale(14),
                top: card_top + state.scale(35),
                right: pad + inner_w - state.scale(14),
                bottom: card_bottom - state.scale(10),
            };
            let mut card_body = to_wide(if state.uninstall_mode {
                "• Stops LumaClip\n• Deletes binaries, shortcuts, startup & Add/Remove Programs entries"
            } else {
                "• LumaClip.exe — 0-MB-idle tray recorder + Studio (WGC/DXGI 10-bit AV1/HEVC)\n• Bundled FFmpeg + FFprobe — Zero separate downloads for exports, trim & audio"
            });
            card_body.pop();
            DrawTextW(hdc, &mut card_body, &mut card_body_rc, DT_LEFT | DT_WORDBREAK);

            // Folder label
            SelectObject(hdc, state.font_bold);
            SetTextColor(hdc, COLOR_TEXT_PRIMARY);
            let mut dir_lbl_rc = RECT {
                left: pad,
                top: state.scale(174),
                right: pad + inner_w,
                bottom: state.scale(194),
            };
            let mut dir_lbl = to_wide(if state.uninstall_mode {
                "Installed Location"
            } else {
                "Destination Folder"
            });
            dir_lbl.pop();
            DrawTextW(hdc, &mut dir_lbl, &mut dir_lbl_rc, DT_LEFT | DT_SINGLELINE);

            // Progress bar track + fill
            let pr = state.progress_rect;
            let track_brush = SelectObject(hdc, state.brush_surface);
            let track_pen = SelectObject(hdc, state.pen_border);
            let pr_rad = state.scale(6);
            let _ = RoundRect(hdc, pr.left, pr.top, pr.right, pr.bottom, pr_rad, pr_rad);
            SelectObject(hdc, track_brush);
            SelectObject(hdc, track_pen);

            if state.progress_pct > 0 {
                let fill_w = ((pr.right - pr.left - 2) * state.progress_pct.min(100) as i32) / 100;
                if fill_w > 2 {
                    let fill_color = if state.error_state {
                        COLOR_DANGER
                    } else if state.completed {
                        COLOR_SUCCESS
                    } else {
                        COLOR_ACCENT
                    };
                    let fill_brush = CreateSolidBrush(fill_color);
                    let fill_rc = RECT {
                        left: pr.left + 1,
                        top: pr.top + 1,
                        right: pr.left + 1 + fill_w,
                        bottom: pr.bottom - 1,
                    };
                    FillRect(hdc, &fill_rc, fill_brush);
                    let _ = DeleteObject(fill_brush);
                }
            }

            // Status line beneath progress bar
            SelectObject(hdc, state.font_small);
            SetTextColor(
                hdc,
                if state.error_state {
                    COLOR_DANGER
                } else if state.completed {
                    COLOR_SUCCESS
                } else {
                    COLOR_TEXT_SUBTLE
                },
            );
            let mut status_rc = RECT {
                left: pad,
                top: pr.bottom + state.scale(8),
                right: pad + inner_w,
                bottom: pr.bottom + state.scale(28),
            };
            let mut status_w = to_wide(&state.status_text);
            status_w.pop();
            DrawTextW(hdc, &mut status_w, &mut status_rc, DT_LEFT | DT_SINGLELINE);

            // Subtle divider line above action buttons
            let div_rc = RECT {
                left: pad,
                top: pr.bottom + state.scale(34),
                right: pad + inner_w,
                bottom: pr.bottom + state.scale(35),
            };
            let border_brush = CreateSolidBrush(COLOR_BORDER);
            FrameRect(hdc, &div_rc, border_brush);
            let _ = DeleteObject(border_brush);
            let _ = DeleteObject(accent_brush);
            SelectObject(hdc, title_font_old);

            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            match id {
                IDC_BTN_BROWSE if !state.in_progress && !state.completed => {
                    let current = PathBuf::from(get_edit_text(hwnd, IDC_EDIT_DIR));
                    if let Some(chosen) = pick_install_folder_dialog(hwnd, &current) {
                        let final_path = if chosen
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(|n| n.eq_ignore_ascii_case(APP_NAME))
                            .unwrap_or(false)
                        {
                            chosen
                        } else {
                            chosen.join(APP_NAME)
                        };
                        set_control_text(hwnd, IDC_EDIT_DIR, &final_path.to_string_lossy());
                    }
                    LRESULT(0)
                }
                IDC_BTN_CANCEL => {
                    if !state.in_progress {
                        PostQuitMessage(0);
                    }
                    LRESULT(0)
                }
                IDC_BTN_PRIMARY => {
                    if state.completed {
                        PostQuitMessage(0);
                        return LRESULT(0);
                    }
                    if state.in_progress {
                        return LRESULT(0);
                    }

                    state.in_progress = true;
                    state.error_state = false;
                    state.progress_pct = 5;
                    state.status_text = if state.uninstall_mode {
                        "Starting uninstall...".to_string()
                    } else {
                        "Starting installation...".to_string()
                    };

                    for ctrl_id in [
                        IDC_EDIT_DIR,
                        IDC_BTN_BROWSE,
                        IDC_CHK_DESKTOP,
                        IDC_CHK_STARTMENU,
                        IDC_CHK_AUTOSTART,
                        IDC_CHK_LAUNCH,
                        IDC_BTN_PRIMARY,
                        IDC_BTN_CANCEL,
                    ] {
                        set_control_enabled(hwnd, ctrl_id, false);
                    }
                    let _ = InvalidateRect(hwnd, None, false);

                    let shared = state.shared.clone();
                    let hwnd_val = hwnd.0 as usize;
                    let uninstall_mode = state.uninstall_mode;

                    if uninstall_mode {
                        let target_dir = state.install_dir.clone();
                        std::thread::spawn(move || {
                            let target_hwnd = HWND(hwnd_val as *mut c_void);
                            let res = perform_uninstall(&target_dir, |pct, msg| {
                                if let Ok(mut guard) = shared.lock() {
                                    guard.pct = pct;
                                    guard.status = msg.to_string();
                                }
                                unsafe {
                                    let _ = PostMessageW(
                                        target_hwnd,
                                        WM_APP_PROGRESS,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            });
                            if let Ok(mut guard) = shared.lock() {
                                guard.result = Some(res.map_err(|e| format!("{e:#}")));
                            }
                            unsafe {
                                let _ =
                                    PostMessageW(target_hwnd, WM_APP_DONE, WPARAM(0), LPARAM(0));
                            }
                        });
                    } else {
                        // A folder that holds other things gets a `LumaClip` subfolder.
                        // Work that out here and put it in the box, so the window shows
                        // the folder that is really used (it used to keep showing what
                        // was typed, e.g. `D:\Games` for an install in `D:\Games\LumaClip`).
                        let install_dir =
                            install_dir_from_text(&get_edit_text(hwnd, IDC_EDIT_DIR));
                        if !install_dir.as_os_str().is_empty() {
                            set_control_text(hwnd, IDC_EDIT_DIR, &install_dir.to_string_lossy());
                        }
                        let cfg = InstallConfig {
                            install_dir,
                            create_desktop_shortcut: is_checked(hwnd, IDC_CHK_DESKTOP),
                            create_start_menu_shortcuts: is_checked(hwnd, IDC_CHK_STARTMENU),
                            autostart_app: is_checked(hwnd, IDC_CHK_AUTOSTART),
                            launch_app: is_checked(hwnd, IDC_CHK_LAUNCH),
                            portable_test: false,
                        };
                        std::thread::spawn(move || {
                            let target_hwnd = HWND(hwnd_val as *mut c_void);
                            let res = perform_install(&cfg, |pct, msg| {
                                if let Ok(mut guard) = shared.lock() {
                                    guard.pct = pct;
                                    guard.status = msg.to_string();
                                }
                                unsafe {
                                    let _ = PostMessageW(
                                        target_hwnd,
                                        WM_APP_PROGRESS,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            });
                            if let Ok(mut guard) = shared.lock() {
                                guard.result = Some(res.map(|_| ()).map_err(|e| format!("{e:#}")));
                            }
                            unsafe {
                                let _ =
                                    PostMessageW(target_hwnd, WM_APP_DONE, WPARAM(0), LPARAM(0));
                            }
                        });
                    }
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
        WM_APP_PROGRESS => {
            if let Ok(guard) = state.shared.lock() {
                state.progress_pct = guard.pct;
                state.status_text = guard.status.clone();
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_APP_DONE => {
            state.in_progress = false;
            let outcome = state
                .shared
                .lock()
                .ok()
                .and_then(|mut g| g.result.take())
                .unwrap_or(Ok(()));
            match outcome {
                Ok(()) => {
                    state.completed = true;
                    state.error_state = false;
                    state.progress_pct = 100;
                    state.status_text = if state.uninstall_mode {
                        "Uninstall complete. Click Finish to exit.".to_string()
                    } else {
                        "Installation complete! Click Finish to exit.".to_string()
                    };
                    set_control_text(hwnd, IDC_BTN_PRIMARY, "Finish");
                    set_control_enabled(hwnd, IDC_BTN_PRIMARY, true);
                }
                Err(err_msg) => {
                    state.completed = false;
                    state.error_state = true;
                    state.status_text = "Action failed. See error message.".to_string();
                    for ctrl_id in [
                        IDC_EDIT_DIR,
                        IDC_BTN_BROWSE,
                        IDC_CHK_DESKTOP,
                        IDC_CHK_STARTMENU,
                        IDC_CHK_AUTOSTART,
                        IDC_CHK_LAUNCH,
                        IDC_BTN_PRIMARY,
                        IDC_BTN_CANCEL,
                    ] {
                        set_control_enabled(hwnd, ctrl_id, true);
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                    show_message_box(
                        Some(hwnd),
                        "LumaClip Setup Error",
                        &err_msg,
                        MB_OK.0 | MB_ICONERROR.0,
                    );
                }
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_CLOSE => {
            if state.in_progress {
                return LRESULT(0);
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub(crate) fn run_gui(opts: &CliOptions) -> Result<()> {
    let uninstall_mode = opts.uninstall;
    let initial_dir = if uninstall_mode {
        resolve_uninstall_target_dir(opts.install_dir.clone())
    } else {
        opts.install_dir.clone().unwrap_or_else(default_install_dir)
    };

    let shared = Arc::new(Mutex::new(ProgressShared {
        pct: 0,
        status: String::new(),
        result: None,
    }));

    let mut state = Box::new(WindowState {
        uninstall_mode,
        install_dir: initial_dir,
        dpi: 96,
        in_progress: false,
        completed: false,
        progress_pct: 0,
        status_text: if uninstall_mode {
            "Ready to uninstall LumaClip.".to_string()
        } else {
            "Ready to install LumaClip.".to_string()
        },
        error_state: false,
        shared,
        hicon: load_embedded_icon(32),
        brush_bg: unsafe { CreateSolidBrush(COLOR_BG) },
        brush_surface: unsafe { CreateSolidBrush(COLOR_SURFACE) },
        pen_border: unsafe { CreatePen(PS_SOLID, 1, COLOR_BORDER) },
        font_title: HFONT::default(),
        font_subtitle: HFONT::default(),
        font_bold: HFONT::default(),
        font_body: HFONT::default(),
        font_small: HFONT::default(),
        progress_rect: RECT::default(),
    });

    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class_name = w!("LumaClipInstallerWindowClass");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: state.brush_bg,
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let window_title = if uninstall_mode {
            w!("LumaClip Uninstaller")
        } else {
            w!("LumaClip Setup")
        };

        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            class_name,
            window_title,
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            100,
            100,
            580,
            510,
            None,
            None,
            hinst,
            Some(&mut *state as *mut WindowState as *const c_void),
        )?;

        let _ = ShowWindow(hwnd, SW_SHOW);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    drop(state);
    let _ = COLOR_TEXT_MUTED;
    Ok(())
}
