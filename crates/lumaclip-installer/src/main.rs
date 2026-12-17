#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{anyhow, bail, Context, Result};
use flate2::read::DeflateDecoder;
use std::ffi::c_void;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, BOOL, COLORREF, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, HANDLE,
    HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, FrameRect, InvalidateRect, RoundRect, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DT_CENTER, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, FF_DONTCARE, FW_BOLD, FW_NORMAL,
    FW_SEMIBOLD, HBRUSH, HDC, HFONT, HPEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Programs, FileOpenDialog, IFileOpenDialog, IShellLinkW,
    SHGetKnownFolderPath, ShellLink, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
    KF_FLAG_DEFAULT, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, CreateWindowExW, DefWindowProcW, DestroyIcon, DispatchMessageW,
    EnumWindows, FindWindowW, GetClientRect, GetDlgItem, GetMessageW, GetPropW, GetSystemMetrics,
    GetWindowLongPtrW, RegisterWindowMessageW,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, LoadCursorW, MessageBoxW,
    PostMessageW, PostQuitMessage, RegisterClassW, SendMessageW, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, SystemParametersInfoW, TranslateMessage, BM_GETCHECK, BM_SETCHECK,
    BS_AUTOCHECKBOX, BS_OWNERDRAW, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, ES_AUTOHSCROLL,
    GWLP_USERDATA, HICON, HMENU, HWND_TOP, ICON_BIG, ICON_SMALL, IDC_ARROW, LR_DEFAULTCOLOR,
    MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MSG, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA,
    SWP_NOZORDER, SW_SHOW, WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORBTN,
    WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_PAINT, WM_SETFONT, WM_SETICON,
    WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_OVERLAPPED,
    WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

const PAYLOAD_ICON: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../apps/lumaclip-studio/src-tauri/icons/icon.ico"
));

const BUNDLE_TRAILER_MAGIC: &[u8; 8] = b"LUMAPKG1";
const BUNDLE_TRAILER_LEN: u64 = 24;
const BUNDLE_REQUIRED_FILES: [&str; 1] = ["LumaClip.exe"];

const APP_NAME: &str = "LumaClip";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const APP_PUBLISHER: &str = "LumaClip";
const APP_EXE_NAME: &str = "LumaClip.exe";
const FFMPEG_EXE_NAME: &str = "ffmpeg.exe";
const FFPROBE_EXE_NAME: &str = "ffprobe.exe";
const LEGACY_DAEMON_EXE_NAME: &str = "lumaclip-daemon.exe";
const LEGACY_STUDIO_EXE_NAME: &str = "lumaclip-studio.exe";
const UNINSTALLER_EXE_NAME: &str = "LumaClipUninstaller.exe";

const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "LumaClip";
const LEGACY_RUN_VALUE_NAME: &str = "LumaClipDaemon";
const UNINSTALL_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\LumaClip";

const BST_CHECKED_VAL: isize = 1;
const ODS_SELECTED_FLAG: u32 = 0x0001;
const ODS_DISABLED_FLAG: u32 = 0x0004;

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

// Control IDs
const IDC_EDIT_DIR: i32 = 101;
const IDC_BTN_BROWSE: i32 = 102;
const IDC_CHK_DESKTOP: i32 = 103;
const IDC_CHK_STARTMENU: i32 = 104;
const IDC_CHK_AUTOSTART: i32 = 105;
const IDC_CHK_LAUNCH: i32 = 106;
const IDC_BTN_PRIMARY: i32 = 107;
const IDC_BTN_CANCEL: i32 = 108;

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
const COLOR_TEXT_MUTED: COLORREF = COLORREF(0x00AF9CA3); // #A39CAF -> soft slate
const COLOR_TEXT_SUBTLE: COLORREF = COLORREF(0x00AFA39C); // #9CA3AF
const COLOR_DARK_BTN_TEXT: COLORREF = COLORREF(0x000F0C0B); // #0B0C0F
const COLOR_SUCCESS: COLORREF = COLORREF(0x0099D334); // #34D399
const COLOR_DANGER: COLORREF = COLORREF(0x007171F8); // #F87171

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CliOptions {
    pub silent: bool,
    pub uninstall: bool,
    pub install_dir: Option<PathBuf>,
    pub no_autostart: bool,
    pub no_launch: bool,
    pub no_shortcuts: bool,
    pub portable_test: bool,
    pub help: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPaths {
    pub install_dir: PathBuf,
    pub app_exe: PathBuf,
    pub ffmpeg_exe: PathBuf,
    pub ffprobe_exe: PathBuf,
    pub uninstaller_exe: PathBuf,
    pub desktop_shortcut: Option<PathBuf>,
    pub start_menu_dir: Option<PathBuf>,
    pub start_menu_app_shortcut: Option<PathBuf>,
    pub start_menu_uninstall_shortcut: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct InstallConfig {
    pub install_dir: PathBuf,
    pub create_desktop_shortcut: bool,
    pub create_start_menu_shortcuts: bool,
    pub autostart_app: bool,
    pub launch_app: bool,
    pub portable_test: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallEntry {
    pub display_name: String,
    pub display_version: String,
    pub publisher: String,
    pub install_location: String,
    pub display_icon: String,
    pub uninstall_string: String,
    pub quiet_uninstall_string: String,
    pub estimated_size_kb: u32,
}

impl InstallPaths {
    pub fn resolve(install_dir: PathBuf) -> Self {
        let mut paths = Self::from_env_roots(install_dir);
        // Ask Windows where the Desktop and Start Menu really are. With OneDrive folder
        // backup the Desktop is not %USERPROFILE%\Desktop, and a shortcut written there
        // lands in a stray folder the user never sees.
        if let Some(desktop) = known_folder_path(&FOLDERID_Desktop) {
            paths.desktop_shortcut = Some(desktop.join("LumaClip.lnk"));
        }
        if let Some(programs) = known_folder_path(&FOLDERID_Programs) {
            let dir = programs.join(APP_NAME);
            paths.start_menu_app_shortcut = Some(dir.join("LumaClip.lnk"));
            paths.start_menu_uninstall_shortcut = Some(dir.join("Uninstall LumaClip.lnk"));
            paths.start_menu_dir = Some(dir);
        }
        paths
    }

    /// The locations earlier versions used, built from environment variables. Still needed
    /// to clean up shortcuts those versions created.
    pub fn from_env_roots(install_dir: PathBuf) -> Self {
        let userprofile = std::env::var("USERPROFILE").ok();
        let appdata = std::env::var("APPDATA").ok();
        Self::from_roots(install_dir, userprofile.as_deref(), appdata.as_deref())
    }

    pub fn from_roots(
        install_dir: PathBuf,
        userprofile: Option<&str>,
        appdata: Option<&str>,
    ) -> Self {
        let app_exe = install_dir.join(APP_EXE_NAME);
        let ffmpeg_exe = install_dir.join(FFMPEG_EXE_NAME);
        let ffprobe_exe = install_dir.join(FFPROBE_EXE_NAME);
        let uninstaller_exe = install_dir.join(UNINSTALLER_EXE_NAME);

        let desktop_shortcut = userprofile
            .filter(|s| !s.trim().is_empty())
            .map(|p| PathBuf::from(p).join("Desktop").join("LumaClip.lnk"));

        let start_menu_dir = appdata.filter(|s| !s.trim().is_empty()).map(|p| {
            PathBuf::from(p)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join(APP_NAME)
        });

        let start_menu_app_shortcut = start_menu_dir
            .as_ref()
            .map(|d| d.join("LumaClip.lnk"));
        let start_menu_uninstall_shortcut = start_menu_dir
            .as_ref()
            .map(|d| d.join("Uninstall LumaClip.lnk"));

        Self {
            install_dir,
            app_exe,
            ffmpeg_exe,
            ffprobe_exe,
            uninstaller_exe,
            desktop_shortcut,
            start_menu_dir,
            start_menu_app_shortcut,
            start_menu_uninstall_shortcut,
        }
    }
}

fn known_folder_path(id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let pwstr = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, HANDLE::default()).ok()?;
        let path = pwstr.to_string().ok().filter(|s| !s.trim().is_empty());
        CoTaskMemFree(Some(pwstr.0 as *const c_void));
        path.map(PathBuf::from)
    }
}

/// Where to install when the user typed or passed `raw`. The installer and uninstaller
/// remove every DLL in the install folder, so the folder must be LumaClip's own: a relative
/// path is made absolute, and an existing folder that holds other things (`D:\Games`)
/// gets a `LumaClip` subfolder instead of being used directly.
pub fn normalize_install_dir(raw: &Path) -> PathBuf {
    let dir = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(raw))
            .unwrap_or_else(|_| raw.to_path_buf())
    };
    let named_lumaclip = dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(APP_NAME));
    let is_previous_install = [
        APP_EXE_NAME,
        UNINSTALLER_EXE_NAME,
        LEGACY_STUDIO_EXE_NAME,
        LEGACY_DAEMON_EXE_NAME,
    ]
    .iter()
    .any(|exe| dir.join(exe).is_file());
    let has_other_content = fs::read_dir(&dir)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false);
    if has_other_content && !named_lumaclip && !is_previous_install {
        dir.join(APP_NAME)
    } else {
        dir
    }
}

/// The uninstaller is this same program without the payload. Started without `--uninstall`
/// (double-clicked in the install folder) it used to open as "Install LumaClip" aimed at
/// the live installation.
///
/// "No payload" alone must never be enough: a truncated or re-signed `LumaClipSetup.exe` has
/// no readable payload either, and it has to fail as a damaged installer, not remove the
/// user's installation. So the program must also be the uninstaller by name or sit in the
/// registered install folder, and a silent run is never redirected (scripts pass
/// `--uninstall` themselves).
fn forced_uninstall_mode(
    exe_name: &str,
    has_payload: bool,
    runs_from_install_dir: bool,
    silent: bool,
) -> bool {
    !silent
        && !has_payload
        && (exe_name.eq_ignore_ascii_case(UNINSTALLER_EXE_NAME) || runs_from_install_dir)
}

/// Whether "start with Windows" should be on for this run. An upgrade keeps what the user
/// has now (the app's own Settings switch writes the same registry value); only a first
/// install uses the installer's default.
fn autostart_choice(
    explicitly_disabled: bool,
    existing_install: bool,
    currently_enabled: bool,
    first_install_default: bool,
) -> bool {
    if explicitly_disabled {
        false
    } else if existing_install {
        currently_enabled
    } else {
        first_install_default
    }
}

/// True when the HKCU Run value that starts LumaClip with Windows exists.
fn autostart_is_registered() -> bool {
    let w_key = to_wide(RUN_KEY_PATH);
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(w_key.as_ptr()), 0, KEY_READ, &mut hkey).is_err()
        {
            return false;
        }
        // The value older versions wrote counts too: the install replaces it with the
        // current one, and treating it as "off" would end autostart on that upgrade.
        let found = [RUN_VALUE_NAME, LEGACY_RUN_VALUE_NAME].iter().any(|name| {
            let w_val = to_wide(name);
            RegQueryValueExW(hkey, PCWSTR(w_val.as_ptr()), None, None, None, None).is_ok()
        });
        let _ = RegCloseKey(hkey);
        found
    }
}

pub fn default_install_dir() -> PathBuf {
    let local_appdata = std::env::var("LOCALAPPDATA").ok();
    let userprofile = std::env::var("USERPROFILE").ok();
    default_install_dir_from(local_appdata.as_deref(), userprofile.as_deref())
}

pub fn default_install_dir_from(
    local_appdata: Option<&str>,
    userprofile: Option<&str>,
) -> PathBuf {
    if let Some(la) = local_appdata.filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(la).join(APP_NAME);
    }
    if let Some(up) = userprofile.filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(up)
            .join("AppData")
            .join("Local")
            .join(APP_NAME);
    }
    PathBuf::from(r"C:\Program Files").join(APP_NAME)
}

pub fn autostart_command_line(app_exe: &Path) -> String {
    format!("\"{}\" --minimized", app_exe.display())
}

pub fn uninstall_command_line(uninstaller_exe: &Path) -> String {
    format!("\"{}\" --uninstall", uninstaller_exe.display())
}

pub fn quiet_uninstall_command_line(uninstaller_exe: &Path) -> String {
    format!("\"{}\" --uninstall /S", uninstaller_exe.display())
}

pub fn display_icon_value(app_exe: &Path) -> String {
    format!("{},0", app_exe.display())
}

pub fn build_uninstall_entry(paths: &InstallPaths, installed_payload_bytes: u64) -> UninstallEntry {
    let estimated_size_kb = ((installed_payload_bytes / 1024).max(1)).min(u32::MAX as u64) as u32;
    UninstallEntry {
        display_name: APP_NAME.to_string(),
        display_version: APP_VERSION.to_string(),
        publisher: APP_PUBLISHER.to_string(),
        install_location: paths.install_dir.to_string_lossy().into_owned(),
        display_icon: display_icon_value(&paths.app_exe),
        uninstall_string: uninstall_command_line(&paths.uninstaller_exe),
        quiet_uninstall_string: quiet_uninstall_command_line(&paths.uninstaller_exe),
        estimated_size_kb,
    }
}

pub fn parse_cli_args<I, S>(args: I) -> Result<CliOptions>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut opts = CliOptions::default();
    let mut iter = args.into_iter().skip(1);
    while let Some(arg) = iter.next() {
        let a = arg.as_ref();
        if a.eq_ignore_ascii_case("/S")
            || a.eq_ignore_ascii_case("--silent")
            || a.eq_ignore_ascii_case("-s")
        {
            opts.silent = true;
        } else if a.eq_ignore_ascii_case("--uninstall")
            || a.eq_ignore_ascii_case("/uninstall")
            || a.eq_ignore_ascii_case("-u")
        {
            opts.uninstall = true;
        } else if a.eq_ignore_ascii_case("--no-autostart") {
            opts.no_autostart = true;
        } else if a.eq_ignore_ascii_case("--no-launch") {
            opts.no_launch = true;
        } else if a.eq_ignore_ascii_case("--no-shortcuts") {
            opts.no_shortcuts = true;
        } else if a.eq_ignore_ascii_case("--portable-test") {
            opts.portable_test = true;
        } else if a == "/?" || a == "-?" || a.eq_ignore_ascii_case("--help") || a == "-h" {
            opts.help = true;
        } else if a.eq_ignore_ascii_case("--dir") {
            let val = iter
                .next()
                .ok_or_else(|| anyhow!("Missing path argument after --dir"))?;
            let trimmed = val.as_ref().trim();
            if trimmed.is_empty() {
                bail!("--dir path cannot be empty");
            }
            opts.install_dir = Some(PathBuf::from(trimmed));
        } else if let Some(rest) = a
            .strip_prefix("--dir=")
            .or_else(|| a.strip_prefix("--DIR="))
        {
            let trimmed = rest.trim();
            if trimmed.is_empty() {
                bail!("--dir= path cannot be empty");
            }
            opts.install_dir = Some(PathBuf::from(trimmed));
        } else {
            bail!("Unknown installer argument: {a}");
        }
    }
    Ok(opts)
}

#[derive(Debug, Clone)]
struct BundleEntry {
    name: String,
    method: u16,
    crc32: u32,
    comp_size: u64,
    uncomp_size: u64,
    local_header_offset: u64,
}

#[derive(Debug, Clone)]
struct AppendedBundle {
    zip_offset: u64,
    entries: Vec<BundleEntry>,
}

fn read_u16_le(buf: &[u8]) -> u16 {
    u16::from_le_bytes([buf[0], buf[1]])
}

fn read_u32_le(buf: &[u8]) -> u32 {
    u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])
}

fn read_u64_le(buf: &[u8]) -> u64 {
    u64::from_le_bytes([
        buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
    ])
}

fn parse_appended_bundle(exe_path: &Path) -> Result<AppendedBundle> {
    let mut f = fs::File::open(exe_path)
        .with_context(|| format!("Failed to open installer executable {}", exe_path.display()))?;
    let total_len = f.metadata()?.len();
    if total_len < BUNDLE_TRAILER_LEN + 22 {
        bail!("Installer binary is missing embedded release bundle trailer");
    }

    f.seek(SeekFrom::Start(total_len - BUNDLE_TRAILER_LEN))?;
    let mut trailer = [0u8; 24];
    f.read_exact(&mut trailer)?;
    if &trailer[16..24] != BUNDLE_TRAILER_MAGIC {
        bail!(
            "Installer payload bundle is missing. Build via scripts/build-release.ps1 to package LumaClip.exe, ffmpeg.exe, and ffprobe.exe."
        );
    }

    let zip_offset = read_u64_le(&trailer[0..8]);
    let zip_len = read_u64_le(&trailer[8..16]);
    if zip_len < 22 || zip_offset + zip_len + BUNDLE_TRAILER_LEN != total_len {
        bail!("Corrupt embedded bundle trailer offsets");
    }

    // Locate PKZIP EOCD (0x06054b50) near end of embedded ZIP slice
    let tail_scan = zip_len.min(65_557) as usize;
    f.seek(SeekFrom::Start(zip_offset + zip_len - tail_scan as u64))?;
    let mut tail = vec![0u8; tail_scan];
    f.read_exact(&mut tail)?;

    let eocd_pos = (0..=tail_scan.saturating_sub(22))
        .rev()
        .find(|&i| &tail[i..i + 4] == b"PK\x05\x06")
        .ok_or_else(|| anyhow!("Missing ZIP End of Central Directory record"))?;

    let entry_count = read_u16_le(&tail[eocd_pos + 10..eocd_pos + 12]) as usize;
    let cd_size = read_u32_le(&tail[eocd_pos + 12..eocd_pos + 16]) as u64;
    let cd_offset = read_u32_le(&tail[eocd_pos + 16..eocd_pos + 20]) as u64;
    if cd_offset + cd_size > zip_len {
        bail!("Invalid ZIP Central Directory bounds");
    }

    f.seek(SeekFrom::Start(zip_offset + cd_offset))?;
    let mut cd_buf = vec![0u8; cd_size as usize];
    f.read_exact(&mut cd_buf)?;

    let mut cursor = 0usize;
    let mut entries = Vec::with_capacity(entry_count);
    for _ in 0..entry_count {
        if cursor + 46 > cd_buf.len() || &cd_buf[cursor..cursor + 4] != b"PK\x01\x02" {
            bail!("Invalid ZIP Central Directory header");
        }
        let method = read_u16_le(&cd_buf[cursor + 10..cursor + 12]);
        let crc32 = read_u32_le(&cd_buf[cursor + 16..cursor + 20]);
        let mut comp_size = read_u32_le(&cd_buf[cursor + 20..cursor + 24]) as u64;
        let mut uncomp_size = read_u32_le(&cd_buf[cursor + 24..cursor + 28]) as u64;
        let name_len = read_u16_le(&cd_buf[cursor + 28..cursor + 30]) as usize;
        let extra_len = read_u16_le(&cd_buf[cursor + 30..cursor + 32]) as usize;
        let comment_len = read_u16_le(&cd_buf[cursor + 32..cursor + 34]) as usize;
        let mut local_off = read_u32_le(&cd_buf[cursor + 42..cursor + 46]) as u64;

        let name_start = cursor + 46;
        let extra_start = name_start + name_len;
        let next = extra_start + extra_len + comment_len;
        if next > cd_buf.len() {
            bail!("Truncated ZIP Central Directory entry");
        }
        let name = String::from_utf8_lossy(&cd_buf[name_start..extra_start]).into_owned();

        // Parse optional Zip64 extra field (tag 0x0001)
        let extra = &cd_buf[extra_start..extra_start + extra_len];
        let mut ex_pos = 0usize;
        while ex_pos + 4 <= extra.len() {
            let tag = read_u16_le(&extra[ex_pos..ex_pos + 2]);
            let sz = read_u16_le(&extra[ex_pos + 2..ex_pos + 4]) as usize;
            let data = &extra[ex_pos + 4..(ex_pos + 4 + sz).min(extra.len())];
            if tag == 0x0001 {
                let mut d_pos = 0usize;
                if uncomp_size == 0xFFFF_FFFF && d_pos + 8 <= data.len() {
                    uncomp_size = read_u64_le(&data[d_pos..d_pos + 8]);
                    d_pos += 8;
                }
                if comp_size == 0xFFFF_FFFF && d_pos + 8 <= data.len() {
                    comp_size = read_u64_le(&data[d_pos..d_pos + 8]);
                    d_pos += 8;
                }
                if local_off == 0xFFFF_FFFF && d_pos + 8 <= data.len() {
                    local_off = read_u64_le(&data[d_pos..d_pos + 8]);
                }
                break;
            }
            ex_pos += 4 + sz;
        }

        entries.push(BundleEntry {
            name,
            method,
            crc32,
            comp_size,
            uncomp_size,
            local_header_offset: local_off,
        });
        cursor = next;
    }

    for req in BUNDLE_REQUIRED_FILES {
        if !entries
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case(req) && e.uncomp_size >= 1024)
        {
            bail!("Embedded release bundle is missing required binary: {req}");
        }
    }

    for entry in &entries {
        if !is_safe_bundle_entry_name(&entry.name) {
            bail!("Unsafe or unsupported entry in embedded bundle: {}", entry.name);
        }
    }

    Ok(AppendedBundle {
        zip_offset,
        entries,
    })
}

/// Licence and build notices of the bundled FFmpeg. Its GPL/LGPL terms require the licence
/// text to accompany the binaries, so these travel in the payload and are installed next to
/// `ffmpeg.exe`. They are the only payload entries that are not PE files.
const BUNDLE_NOTICE_FILES: &[&str] = &["FFMPEG-LICENSE.txt", "FFMPEG-README.txt"];

fn is_bundle_notice_file(name: &str) -> bool {
    BUNDLE_NOTICE_FILES.iter().any(|n| n.eq_ignore_ascii_case(name))
}

fn is_safe_bundle_entry_name(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':', '\0']) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".exe") || lower.ends_with(".dll") || is_bundle_notice_file(name)
}

fn extract_bundle_entry(
    exe_path: &Path,
    zip_offset: u64,
    entry: &BundleEntry,
    dest_path: &Path,
) -> Result<()> {
    let mut src = fs::File::open(exe_path)?;
    src.seek(SeekFrom::Start(zip_offset + entry.local_header_offset))?;
    let mut lfh = [0u8; 30];
    src.read_exact(&mut lfh)?;
    if &lfh[0..4] != b"PK\x03\x04" {
        bail!("Invalid ZIP local file header for {}", entry.name);
    }
    let name_len = read_u16_le(&lfh[26..28]) as u64;
    let extra_len = read_u16_le(&lfh[28..30]) as u64;
    src.seek(SeekFrom::Current((name_len + extra_len) as i64))?;

    let tmp_path = dest_path.with_extension("tmp");
    let limited = src.take(entry.comp_size);
    let mut decoder: Box<dyn Read> = match entry.method {
        0 => Box::new(limited),
        8 => Box::new(DeflateDecoder::new(limited)),
        other => bail!("Unsupported ZIP compression method {other} for {}", entry.name),
    };

    let res = (|| -> Result<()> {
        let mut out = fs::File::create(&tmp_path)
            .with_context(|| format!("Failed to create {}", tmp_path.display()))?;
        let mut hasher = crc32fast::Hasher::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total_written = 0u64;
        let mut first_two = [0u8; 2];

        loop {
            let n = decoder.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if total_written == 0 && n >= 2 {
                first_two.copy_from_slice(&buf[..2]);
            } else if total_written < 2 {
                for (i, &b) in buf[..n].iter().enumerate() {
                    let idx = total_written as usize + i;
                    if idx < 2 {
                        first_two[idx] = b;
                    }
                }
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            total_written += n as u64;
        }
        out.flush()?;
        drop(out);

        if total_written != entry.uncomp_size {
            bail!(
                "Extracted size mismatch for {}: expected {} bytes, got {}",
                entry.name,
                entry.uncomp_size,
                total_written
            );
        }
        let actual_crc = hasher.finalize();
        if actual_crc != entry.crc32 {
            bail!(
                "CRC32 checksum mismatch for {} (expected {:08x}, got {:08x})",
                entry.name,
                entry.crc32,
                actual_crc
            );
        }
        if &first_two != b"MZ" && !is_bundle_notice_file(&entry.name) {
            bail!("Extracted binary {} is not a valid PE executable", entry.name);
        }

        let mut last_err = None;
        for attempt in 0..8 {
            let _ = remove_file_if_exists(dest_path);
            match fs::rename(&tmp_path, dest_path) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_err = Some(e);
                    if attempt < 7 {
                        std::thread::sleep(Duration::from_millis(150));
                    }
                }
            }
        }
        Err(last_err.unwrap()).with_context(|| format!("Failed to finalize {}", dest_path.display()))
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

fn write_uninstaller_stub(installer_exe: &Path, stub_len: u64, dest_path: &Path) -> Result<()> {
    if paths_refer_same_file(installer_exe, dest_path) {
        return Ok(());
    }
    let tmp_path = dest_path.with_extension("tmp");
    let mut src = fs::File::open(installer_exe)?;
    let mut out = fs::File::create(&tmp_path)
        .with_context(|| format!("Failed to create {}", tmp_path.display()))?;
    let mut reader = Read::by_ref(&mut src).take(stub_len);
    io::copy(&mut reader, &mut out)?;
    out.flush()?;
    drop(out);

    for attempt in 0..8 {
        let _ = remove_file_if_exists(dest_path);
        match fs::rename(&tmp_path, dest_path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if attempt == 7 {
                    let _ = fs::remove_file(&tmp_path);
                    return Err(e)
                        .with_context(|| format!("Failed to install uninstaller {}", dest_path.display()));
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    }
    Ok(())
}

fn validate_embedded_payloads() -> Result<()> {
    if PAYLOAD_ICON.len() < 22 {
        bail!("Embedded icon.ico payload is invalid or missing");
    }
    Ok(())
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn show_message_box(hwnd: Option<HWND>, title: &str, msg: &str, flags: u32) {
    let w_title = to_wide(title);
    let w_msg = to_wide(msg);
    unsafe {
        MessageBoxW(
            hwnd.unwrap_or_default(),
            PCWSTR(w_msg.as_ptr()),
            PCWSTR(w_title.as_ptr()),
            windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE(flags),
        );
    }
}

struct ComApartmentGuard(bool);

impl ComApartmentGuard {
    fn new() -> Result<Self> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if hr.is_ok() {
                Ok(Self(true))
            } else {
                // RPC_E_CHANGED_MODE (0x80010106) means COM is already initialized on this thread.
                Ok(Self(false))
            }
        }
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct OwnedMutex(HANDLE);

impl OwnedMutex {
    /// `Err(())` when another Setup or uninstaller is already running. `Ok(None)` when the
    /// mutex could not be created at all: that must not block setup.
    fn acquire_single_instance(name: PCWSTR) -> std::result::Result<Option<Self>, ()> {
        unsafe {
            match CreateMutexW(None, false, name) {
                Ok(handle) => {
                    if GetLastError() == ERROR_ALREADY_EXISTS {
                        let _ = CloseHandle(handle);
                        Err(())
                    } else {
                        Ok(Some(Self(handle)))
                    }
                }
                Err(_) => Ok(None),
            }
        }
    }
}

impl Drop for OwnedMutex {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

unsafe extern "system" fn enum_close_matching_pid(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let target_pids = &*(lparam.0 as *const Vec<u32>);
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != 0 && target_pids.contains(&pid) {
        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    BOOL(1)
}

fn find_pids_by_exe_names(names: &[&str]) -> Result<Vec<u32>> {
    let self_pid = std::process::id();
    let mut pids = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
            .context("CreateToolhelp32Snapshot failed")?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe = String::from_utf16_lossy(&entry.szExeFile[..end]);
                if entry.th32ProcessID != self_pid
                    && names.iter().any(|target| exe.eq_ignore_ascii_case(target))
                {
                    pids.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    Ok(pids)
}

/// LumaClip's tray window, the message that asks it to quit, and the window property by
/// which a LumaClip that understands the message is recognised. The same three names are
/// in the app (`tray.rs`); a test there compares them.
const TRAY_WINDOW_CLASS: PCWSTR = w!("LumaClipUnifiedTrayWindow");
const QUIT_MSG_NAME: PCWSTR = w!("LumaClipQuit");
const ACCEPTS_QUIT_PROP: PCWSTR = w!("LumaClipAcceptsQuit");

/// How long a LumaClip that was asked to quit gets to write a recording in progress and
/// finish its saves before it is ended like one that was not asked.
const GRACEFUL_QUIT_WAIT: Duration = Duration::from_secs(30);

/// Asks the LumaClip whose tray window has class `tray_class` to quit, as "Quit" in its
/// tray menu does. Returns the id of the process that was asked, if one that understands
/// the request was found; an older LumaClip has the window but not the property and is
/// left to the caller.
fn request_graceful_quit(tray_class: PCWSTR) -> Option<u32> {
    unsafe {
        let hwnd = FindWindowW(tray_class, PCWSTR::null()).ok()?;
        if hwnd.0.is_null() || GetPropW(hwnd, ACCEPTS_QUIT_PROP).0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let quit = RegisterWindowMessageW(QUIT_MSG_NAME);
        if pid == 0 || quit == 0 {
            return None;
        }
        PostMessageW(hwnd, quit, WPARAM(0), LPARAM(0)).ok()?;
        Some(pid)
    }
}

/// `note`: told what is being waited for once a LumaClip was asked to quit.
fn stop_running_lumaclip_processes(mut note: impl FnMut(&str)) -> Result<()> {
    let targets = [APP_EXE_NAME, LEGACY_STUDIO_EXE_NAME, LEGACY_DAEMON_EXE_NAME];
    if find_pids_by_exe_names(&targets)?.is_empty() {
        return Ok(());
    }

    // Ending the process cuts off a save that is being written, and leaves a recording
    // in progress to be recovered at the next start. A LumaClip that can be asked to quit
    // is asked first and given time. Only that one process is waited for: a LumaClip in
    // another user's session cannot be asked and would use up the whole wait.
    if let Some(asked) = request_graceful_quit(TRAY_WINDOW_CLASS) {
        note("Waiting for LumaClip to finish saving and close...");
        let deadline = Instant::now() + GRACEFUL_QUIT_WAIT;
        while Instant::now() < deadline && find_pids_by_exe_names(&targets)?.contains(&asked) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let pids = find_pids_by_exe_names(&targets)?;
    if pids.is_empty() {
        std::thread::sleep(Duration::from_millis(120));
        return Ok(());
    }

    // First ask top-level windows to close gracefully.
    unsafe {
        let _ = EnumWindows(
            Some(enum_close_matching_pid),
            LPARAM(&pids as *const Vec<u32> as isize),
        );
    }

    let deadline = Instant::now() + Duration::from_millis(900);
    while Instant::now() < deadline {
        if find_pids_by_exe_names(&targets)?.is_empty() {
            std::thread::sleep(Duration::from_millis(120));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(75));
    }

    // Force-terminate any remaining LumaClip processes so binary replacement succeeds.
    for pid in find_pids_by_exe_names(&targets)? {
        unsafe {
            if let Ok(hproc) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) {
                let _ = TerminateProcess(hproc, 0);
                let _ = WaitForSingleObject(hproc, 2000);
                let _ = CloseHandle(hproc);
            }
        }
    }

    std::thread::sleep(Duration::from_millis(180));
    Ok(())
}

fn remove_installed_dlls(install_dir: &Path) -> Result<()> {
    if let Ok(entries) = fs::read_dir(install_dir) {
        for entry in entries.filter_map(|e| e.ok()) {
            let p = entry.path();
            if p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("dll"))
                    .unwrap_or(false)
            {
                remove_file_with_retry(&p)?;
            }
        }
    }
    Ok(())
}

fn paths_refer_same_file(a: &Path, b: &Path) -> bool {
    if a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()) {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca
            .to_string_lossy()
            .eq_ignore_ascii_case(&cb.to_string_lossy()),
        _ => false,
    }
}

fn normalize_win_path_lower(p: &Path) -> String {
    let canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = canon.to_string_lossy().to_ascii_lowercase();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

fn is_path_inside_dir(file: &Path, dir: &Path) -> bool {
    let f = normalize_win_path_lower(file);
    let mut d = normalize_win_path_lower(dir);
    while d.ends_with('\\') || d.ends_with('/') {
        d.pop();
    }
    if d.is_empty() {
        return false;
    }
    f == d
        || f.strip_prefix(&d)
            .map(|rest| rest.starts_with('\\') || rest.starts_with('/'))
            .unwrap_or(false)
}

fn create_shortcut(
    lnk_path: &Path,
    target_exe: &Path,
    args: &str,
    working_dir: &Path,
    description: &str,
    icon_path: &Path,
) -> Result<()> {
    if let Some(parent) = lnk_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create shortcut dir {}", parent.display()))?;
    }

    let _com = ComApartmentGuard::new()?;
    unsafe {
        let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .context("Failed to create ShellLink COM object")?;

        let w_target = to_wide(&target_exe.to_string_lossy());
        shell_link
            .SetPath(PCWSTR(w_target.as_ptr()))
            .context("IShellLinkW::SetPath failed")?;

        if !args.is_empty() {
            let w_args = to_wide(args);
            shell_link
                .SetArguments(PCWSTR(w_args.as_ptr()))
                .context("IShellLinkW::SetArguments failed")?;
        }

        let w_work = to_wide(&working_dir.to_string_lossy());
        shell_link
            .SetWorkingDirectory(PCWSTR(w_work.as_ptr()))
            .context("IShellLinkW::SetWorkingDirectory failed")?;

        let w_desc = to_wide(description);
        shell_link
            .SetDescription(PCWSTR(w_desc.as_ptr()))
            .context("IShellLinkW::SetDescription failed")?;

        let w_icon = to_wide(&icon_path.to_string_lossy());
        shell_link
            .SetIconLocation(PCWSTR(w_icon.as_ptr()), 0)
            .context("IShellLinkW::SetIconLocation failed")?;

        let persist: IPersistFile = shell_link
            .cast()
            .context("Failed to query IPersistFile from IShellLinkW")?;
        let w_lnk = to_wide(&lnk_path.to_string_lossy());
        persist
            .Save(PCWSTR(w_lnk.as_ptr()), true)
            .with_context(|| format!("Failed to save shortcut {}", lnk_path.display()))?;
    }
    Ok(())
}

fn reg_set_sz(hkey: HKEY, name: &str, value: &str) -> Result<()> {
    let w_name = to_wide(name);
    let w_val = to_wide(value);
    let bytes = unsafe {
        std::slice::from_raw_parts(w_val.as_ptr() as *const u8, w_val.len() * 2)
    };
    unsafe {
        RegSetValueExW(hkey, PCWSTR(w_name.as_ptr()), 0, REG_SZ, Some(bytes))
            .ok()
            .with_context(|| format!("Failed to set registry string '{name}'"))
    }
}

fn reg_set_dword(hkey: HKEY, name: &str, value: u32) -> Result<()> {
    let w_name = to_wide(name);
    let bytes = value.to_le_bytes();
    unsafe {
        RegSetValueExW(hkey, PCWSTR(w_name.as_ptr()), 0, REG_DWORD, Some(&bytes))
            .ok()
            .with_context(|| format!("Failed to set registry DWORD '{name}'"))
    }
}

fn reg_delete_value_if_present(hkey: HKEY, name: &str) -> Result<()> {
    let w_val_name = to_wide(name);
    unsafe {
        let del_res = RegDeleteValueW(hkey, PCWSTR(w_val_name.as_ptr()));
        if del_res != ERROR_FILE_NOT_FOUND {
            del_res
                .ok()
                .with_context(|| format!("Failed to remove HKCU Run {name} entry"))?;
        }
    }
    Ok(())
}

fn set_autostart_registry(enabled: bool, app_exe: &Path) -> Result<()> {
    let w_key = to_wide(RUN_KEY_PATH);
    unsafe {
        if enabled {
            let mut hkey = HKEY::default();
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(w_key.as_ptr()),
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            )
            .ok()
            .context("Failed to open HKCU Run registry key")?;
            let res = (|| {
                let _ = reg_delete_value_if_present(hkey, LEGACY_RUN_VALUE_NAME);
                reg_set_sz(hkey, RUN_VALUE_NAME, &autostart_command_line(app_exe))
            })();
            let _ = RegCloseKey(hkey);
            res
        } else {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(w_key.as_ptr()),
                0,
                KEY_WRITE,
                &mut hkey,
            )
            .is_ok()
            {
                let res: Result<()> = (|| {
                    reg_delete_value_if_present(hkey, RUN_VALUE_NAME)?;
                    reg_delete_value_if_present(hkey, LEGACY_RUN_VALUE_NAME)?;
                    Ok(())
                })();
                let _ = RegCloseKey(hkey);
                res?;
            }
            Ok(())
        }
    }
}

fn write_uninstall_registry(entry: &UninstallEntry) -> Result<()> {
    let w_key = to_wide(UNINSTALL_KEY_PATH);
    unsafe {
        let mut hkey = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(w_key.as_ptr()),
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .ok()
        .context("Failed to create Uninstall registry key")?;

        let res = (|| {
            reg_set_sz(hkey, "DisplayName", &entry.display_name)?;
            reg_set_sz(hkey, "DisplayVersion", &entry.display_version)?;
            reg_set_sz(hkey, "Publisher", &entry.publisher)?;
            reg_set_sz(hkey, "InstallLocation", &entry.install_location)?;
            reg_set_sz(hkey, "DisplayIcon", &entry.display_icon)?;
            reg_set_sz(hkey, "UninstallString", &entry.uninstall_string)?;
            reg_set_sz(hkey, "QuietUninstallString", &entry.quiet_uninstall_string)?;
            reg_set_dword(hkey, "NoModify", 1)?;
            reg_set_dword(hkey, "NoRepair", 1)?;
            reg_set_dword(hkey, "EstimatedSize", entry.estimated_size_kb)?;
            Ok(())
        })();

        let _ = RegCloseKey(hkey);
        res
    }
}

fn read_uninstall_install_location() -> Option<PathBuf> {
    let w_key = to_wide(UNINSTALL_KEY_PATH);
    let w_val = to_wide("InstallLocation");
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(w_key.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
        let mut buf_bytes = [0u8; 1024];
        let mut size = buf_bytes.len() as u32;
        let status = RegQueryValueExW(
            hkey,
            PCWSTR(w_val.as_ptr()),
            None,
            None,
            Some(buf_bytes.as_mut_ptr()),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        if status.is_err() || size < 2 {
            return None;
        }
        let u16_len = (size as usize) / 2;
        let mut wide = Vec::with_capacity(u16_len);
        for chunk in buf_bytes[..u16_len * 2].chunks_exact(2) {
            wide.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        while wide.last() == Some(&0) {
            wide.pop();
        }
        let s = String::from_utf16_lossy(&wide);
        if s.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(s))
        }
    }
}

fn delete_uninstall_registry() -> Result<()> {
    let w_key = to_wide(UNINSTALL_KEY_PATH);
    unsafe {
        let status = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(w_key.as_ptr()));
        if status != ERROR_FILE_NOT_FOUND {
            status
                .ok()
                .context("Failed to remove Uninstall registry key")?;
        }
    }
    Ok(())
}

fn resolve_uninstall_target_dir(explicit_dir: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = explicit_dir {
        return dir;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let is_uninstaller = exe
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case(UNINSTALLER_EXE_NAME))
                .unwrap_or(false);
            if is_uninstaller
                || parent.join(APP_EXE_NAME).is_file()
                || parent.join(LEGACY_STUDIO_EXE_NAME).is_file()
                || parent.join(LEGACY_DAEMON_EXE_NAME).is_file()
            {
                return parent.to_path_buf();
            }
        }
    }
    if let Some(loc) = read_uninstall_install_location() {
        return loc;
    }
    default_install_dir()
}

fn remove_file_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("Failed to remove {}", path.display())),
    }
}

fn remove_file_with_retry(path: &Path) -> Result<()> {
    let mut last_err = None;
    for attempt in 0..8 {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 7 {
                    std::thread::sleep(Duration::from_millis(150));
                }
            }
        }
    }
    Err(last_err.unwrap()).with_context(|| format!("Failed to remove {}", path.display()))
}

fn remove_legacy_shortcuts(paths: &InstallPaths) {
    if let Some(desktop_lnk) = &paths.desktop_shortcut {
        if let Some(desktop_dir) = desktop_lnk.parent() {
            let _ = remove_file_if_exists(&desktop_dir.join("LumaClip Studio.lnk"));
        }
    }
    if let Some(sm_dir) = &paths.start_menu_dir {
        let _ = remove_file_if_exists(&sm_dir.join("LumaClip Studio.lnk"));
    }
}

fn perform_install<F>(cfg: &InstallConfig, mut on_progress: F) -> Result<InstallPaths>
where
    F: FnMut(u32, &str),
{
    validate_embedded_payloads()?;
    if cfg.install_dir.as_os_str().is_empty() {
        bail!("Install directory cannot be empty");
    }

    let paths = InstallPaths::resolve(normalize_install_dir(&cfg.install_dir));

    // Read the embedded release before touching anything: a damaged download used to stop
    // the running app and delete the existing FFmpeg and DLLs first, and only then fail.
    let current_exe = std::env::current_exe().context("Failed to locate current installer exe")?;
    let bundle = parse_appended_bundle(&current_exe)?;

    on_progress(10, "Stopping running LumaClip processes...");
    stop_running_lumaclip_processes(|waiting_for| on_progress(10, waiting_for))?;

    on_progress(25, "Creating installation directory...");
    fs::create_dir_all(&paths.install_dir)
        .with_context(|| format!("Failed to create {}", paths.install_dir.display()))?;

    on_progress(40, "Cleaning up previous binaries & DLLs...");
    remove_file_with_retry(&paths.install_dir.join(LEGACY_DAEMON_EXE_NAME))?;
    remove_file_with_retry(&paths.install_dir.join(LEGACY_STUDIO_EXE_NAME))?;
    remove_file_with_retry(&paths.ffmpeg_exe)?;
    remove_file_with_retry(&paths.ffprobe_exe)?;
    remove_installed_dlls(&paths.install_dir)?;

    let mut installed_payload_bytes = bundle.zip_offset;
    let total_entries = bundle.entries.len().max(1);
    for (idx, entry) in bundle.entries.iter().enumerate() {
        let pct = 45 + ((idx * 38) / total_entries) as u32;
        on_progress(pct, &format!("Installing {}...", entry.name));
        let dest_path = paths.install_dir.join(&entry.name);
        extract_bundle_entry(&current_exe, bundle.zip_offset, entry, &dest_path)?;
        installed_payload_bytes = installed_payload_bytes.saturating_add(entry.uncomp_size);
    }

    on_progress(86, "Installing uninstaller...");
    write_uninstaller_stub(&current_exe, bundle.zip_offset, &paths.uninstaller_exe)?;

    on_progress(90, "Creating shortcuts & Windows integration...");
    let mut shortcut_failed = false;
    let mut autostart_failed = false;
    if !cfg.portable_test {
        // Registry first: once the files are in place the app must have its Add/Remove
        // Programs entry, whatever happens to the (optional) shortcuts below.
        let entry = build_uninstall_entry(&paths, installed_payload_bytes);
        write_uninstall_registry(&entry)?;
        // Security software often blocks writes to the Run key. That must not abort an
        // install whose files are already in place.
        autostart_failed = set_autostart_registry(cfg.autostart_app, &paths.app_exe).is_err();

        remove_legacy_shortcuts(&paths);
        // Shortcuts that an earlier version put in the environment-variable locations.
        let old = InstallPaths::from_env_roots(paths.install_dir.clone());
        remove_legacy_shortcuts(&old);
        for (old_lnk, new_lnk) in [
            (&old.desktop_shortcut, &paths.desktop_shortcut),
            (&old.start_menu_app_shortcut, &paths.start_menu_app_shortcut),
            (&old.start_menu_uninstall_shortcut, &paths.start_menu_uninstall_shortcut),
        ] {
            if old_lnk != new_lnk {
                if let Some(lnk) = old_lnk {
                    let _ = remove_file_if_exists(lnk);
                }
            }
        }

        let description = "LumaClip — RTX 40+ AV1 10-bit HDR Recorder & Studio";
        if cfg.create_desktop_shortcut {
            if let Some(desktop_lnk) = &paths.desktop_shortcut {
                shortcut_failed |= create_shortcut(
                    desktop_lnk,
                    &paths.app_exe,
                    "",
                    &paths.install_dir,
                    description,
                    &paths.app_exe,
                )
                .is_err();
            }
        }

        if cfg.create_start_menu_shortcuts {
            if let Some(app_lnk) = &paths.start_menu_app_shortcut {
                shortcut_failed |= create_shortcut(
                    app_lnk,
                    &paths.app_exe,
                    "",
                    &paths.install_dir,
                    description,
                    &paths.app_exe,
                )
                .is_err();
            }
            if let Some(uninst_lnk) = &paths.start_menu_uninstall_shortcut {
                shortcut_failed |= create_shortcut(
                    uninst_lnk,
                    &paths.uninstaller_exe,
                    "--uninstall",
                    &paths.install_dir,
                    "Uninstall LumaClip",
                    &paths.uninstaller_exe,
                )
                .is_err();
            }
        }
    }

    if cfg.launch_app {
        on_progress(96, "Launching LumaClip...");
        Command::new(&paths.app_exe)
            .current_dir(&paths.install_dir)
            .spawn()
            .with_context(|| format!("Failed to launch {}", paths.app_exe.display()))?;
    }

    on_progress(
        100,
        match (shortcut_failed, autostart_failed) {
            (false, false) => "LumaClip installation complete.",
            (true, false) => "LumaClip is installed (a shortcut could not be created).",
            (false, true) => {
                "LumaClip is installed (start with Windows could not be changed; use Settings in the app)."
            }
            (true, true) => {
                "LumaClip is installed (a shortcut and start with Windows could not be set up)."
            }
        },
    );
    Ok(paths)
}

/// The environment variables the self-delete helper reads its targets from.
const SELF_DELETE_FILE_VAR: &str = "LUMACLIP_REMOVE";
const SELF_DELETE_FOLDER_VAR: &str = "LUMACLIP_REMOVE_DIR";

/// `cmd` arguments that try once a second, `tries` times, to delete the file named by
/// [`SELF_DELETE_FILE_VAR`]. Once it is gone the helper stops; with `then_remove_folder`
/// it first removes the folder named by [`SELF_DELETE_FOLDER_VAR`] if that is empty.
///
/// The targets are not part of the command text. `cmd` rewrites `%i` (the loop variable),
/// `%TEMP%` and the like inside it, quoted or not, so an install folder with such text in
/// its name was never removed: the helper looked for a path that does not exist, took
/// that for "gone" and stopped. A variable read with delayed expansion (`/V:ON`, `!NAME!`)
/// is put in as it is and not read again, whatever characters it holds.
///
/// The folder is removed only when empty (`rmdir` without `/S`). The helper used to run
/// `rmdir /S /Q` on the install folder every second for as long as the uninstaller's
/// window stayed open, which would have deleted a LumaClip installed again into the same
/// folder in that time.
fn self_delete_command(then_remove_folder: bool, tries: u32) -> String {
    let when_gone = if then_remove_folder {
        format!("(rmdir \"!{SELF_DELETE_FOLDER_VAR}!\" 2>nul & exit)")
    } else {
        "exit".to_string()
    };
    format!(
        "/V:ON /C for /L %i in (1,1,{tries}) do @(ping 127.0.0.1 -n 2 >nul & del /F /Q \"!{file}!\" 2>nul & if not exist \"!{file}!\" {when_gone})",
        file = SELF_DELETE_FILE_VAR
    )
}

/// The helper process for [`self_delete_command`], ready to be started. It runs from
/// %TEMP% so that its own working directory does not keep the install folder alive.
fn self_delete_helper(file: &Path, then_remove_folder: Option<&Path>, tries: u32) -> Command {
    let mut helper = Command::new("cmd");
    helper
        .raw_arg(self_delete_command(then_remove_folder.is_some(), tries))
        .env(SELF_DELETE_FILE_VAR, file)
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW.0);
    if let Some(folder) = then_remove_folder {
        helper.env(SELF_DELETE_FOLDER_VAR, folder);
    }
    helper
}

/// The folder that the text in the window's install-folder box stands for: what
/// [`perform_install`] will use, so the box can show it before the install starts. Empty
/// text stays empty (the install refuses it).
fn install_dir_from_text(text: &str) -> PathBuf {
    let cleaned = text.trim().trim_matches('"').trim();
    if cleaned.is_empty() {
        PathBuf::new()
    } else {
        normalize_install_dir(Path::new(cleaned))
    }
}

fn perform_uninstall<F>(install_dir: &Path, mut on_progress: F) -> Result<()>
where
    F: FnMut(u32, &str),
{
    let paths = InstallPaths::resolve(install_dir.to_path_buf());

    on_progress(15, "Stopping running LumaClip processes...");
    stop_running_lumaclip_processes(|waiting_for| on_progress(15, waiting_for))?;

    on_progress(35, "Removing startup entry...");
    set_autostart_registry(false, &paths.app_exe)?;

    on_progress(55, "Removing Desktop & Start Menu shortcuts...");
    remove_legacy_shortcuts(&paths);
    // Also where earlier versions put them (environment-variable Desktop / Start Menu).
    let old = InstallPaths::from_env_roots(paths.install_dir.clone());
    remove_legacy_shortcuts(&old);
    for lnk in [
        &old.desktop_shortcut,
        &old.start_menu_app_shortcut,
        &old.start_menu_uninstall_shortcut,
    ]
    .into_iter()
    .flatten()
    {
        let _ = remove_file_if_exists(lnk);
    }
    if let Some(sm_dir) = &old.start_menu_dir {
        let _ = fs::remove_dir(sm_dir);
    }
    if let Some(desktop_lnk) = &paths.desktop_shortcut {
        let _ = remove_file_if_exists(desktop_lnk);
    }
    if let Some(app_lnk) = &paths.start_menu_app_shortcut {
        let _ = remove_file_if_exists(app_lnk);
    }
    if let Some(uninst_lnk) = &paths.start_menu_uninstall_shortcut {
        let _ = remove_file_if_exists(uninst_lnk);
    }
    if let Some(sm_dir) = &paths.start_menu_dir {
        let _ = fs::remove_dir(sm_dir);
    }

    on_progress(78, "Removing installed binaries & shared DLLs...");
    remove_file_with_retry(&paths.app_exe)?;
    remove_file_with_retry(&paths.ffmpeg_exe)?;
    remove_file_with_retry(&paths.ffprobe_exe)?;
    remove_installed_dlls(&paths.install_dir)?;
    for notice in BUNDLE_NOTICE_FILES {
        remove_file_with_retry(&paths.install_dir.join(notice))?;
    }
    remove_file_with_retry(&paths.install_dir.join(LEGACY_STUDIO_EXE_NAME))?;
    remove_file_with_retry(&paths.install_dir.join(LEGACY_DAEMON_EXE_NAME))?;

    // Only now: had this been removed first, a locked file above would leave an installed
    // app with no entry in Settings > Apps to uninstall it from.
    delete_uninstall_registry()?;

    let current_exe = std::env::current_exe().ok();
    let running_from_install_dir = current_exe
        .as_ref()
        .map(|exe| is_path_inside_dir(exe, &paths.install_dir))
        .unwrap_or(false);

    if let Some(ref exe) = current_exe {
        if !paths_refer_same_file(exe, &paths.uninstaller_exe) {
            let _ = remove_file_with_retry(&paths.uninstaller_exe);
        }
    } else {
        let _ = remove_file_with_retry(&paths.uninstaller_exe);
    }

    on_progress(92, "Finalizing cleanup...");
    if running_from_install_dir {
        if let Some(self_exe) = current_exe {
            // Check whether only `self_exe` remains inside `install_dir`.
            let only_self_remains = fs::read_dir(&paths.install_dir)
                .map(|entries| {
                    entries.filter_map(|e| e.ok()).all(|e| {
                        paths_refer_same_file(&e.path(), &self_exe)
                    })
                })
                .unwrap_or(false);

            // This program cannot delete itself while it runs, and in the GUI it keeps
            // running until the user clicks Finish. Retry once a second for ten minutes
            // instead of once after one second.
            const TRIES: u32 = 600;
            let folder = only_self_remains.then_some(paths.install_dir.as_path());
            let _ = self_delete_helper(&self_exe, folder, TRIES).spawn();
        }
    } else if paths.install_dir.exists() {
        let _ = fs::remove_dir(&paths.install_dir);
    }

    on_progress(100, "LumaClip has been uninstalled.");
    Ok(())
}

// ============================================================================
// Native Dark-Themed Win32 GUI
// ============================================================================

struct ProgressShared {
    pct: u32,
    status: String,
    result: Option<Result<(), String>>,
}

struct WindowState {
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

fn load_embedded_icon(desired_px: i32) -> HICON {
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

fn enable_immersive_dark_titlebar(hwnd: HWND) {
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

fn pick_install_folder_dialog(owner: HWND, current: &Path) -> Option<PathBuf> {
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

fn get_edit_text(hwnd: HWND, id: i32) -> String {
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

fn is_checked(hwnd: HWND, id: i32) -> bool {
    unsafe {
        let Ok(ctrl) = GetDlgItem(hwnd, id) else {
            return false;
        };
        SendMessageW(ctrl, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == BST_CHECKED_VAL
    }
}

fn set_control_enabled(hwnd: HWND, id: i32, enabled: bool) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(hwnd, id) {
            let _ = EnableWindow(ctrl, BOOL(if enabled { 1 } else { 0 }));
        }
    }
}

fn set_control_text(hwnd: HWND, id: i32, text: &str) {
    unsafe {
        if let Ok(ctrl) = GetDlgItem(hwnd, id) {
            let w_text = to_wide(text);
            let _ = SetWindowTextW(ctrl, PCWSTR(w_text.as_ptr()));
        }
    }
}

fn create_child(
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

unsafe extern "system" fn wnd_proc(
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

fn run_gui(opts: &CliOptions) -> Result<()> {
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

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let opts = match parse_cli_args(std::env::args()) {
        Ok(o) => o,
        Err(e) => {
            show_message_box(
                None,
                "LumaClip Setup",
                &format!("Invalid command line option:\n{e}\n\nSupported flags:\n  /S, --silent\n  --dir <path>\n  --no-autostart\n  --no-launch\n  --uninstall"),
                MB_OK.0 | MB_ICONERROR.0,
            );
            std::process::exit(2);
        }
    };

    if opts.help {
        if !opts.silent {
            show_message_box(
                None,
                "LumaClip Setup — CLI Usage",
                "LumaClipSetup.exe [options]\n\n  /S, --silent       Non-interactive silent install/uninstall\n  --dir <path>       Custom installation directory\n  --no-autostart     Do not start LumaClip minimized in tray at Windows logon\n  --no-launch        Do not launch LumaClip after install\n  --no-shortcuts     Skip Desktop & Start Menu shortcuts\n  --uninstall        Uninstall LumaClip",
                MB_OK.0 | MB_ICONINFORMATION.0,
            );
        }
        return;
    }

    // Two instances would delete each other's freshly written files.
    let Ok(_installer_mutex) =
        OwnedMutex::acquire_single_instance(w!("Local\\LumaClipInstallerMutex"))
    else {
        if !opts.silent {
            show_message_box(
                None,
                "LumaClip Setup",
                "LumaClip Setup is already running.",
                MB_OK.0 | MB_ICONINFORMATION.0,
            );
        }
        std::process::exit(3);
    };

    let mut opts = opts;
    if !opts.uninstall {
        let exe = std::env::current_exe().ok();
        let exe_name = exe
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let has_payload = exe.as_deref().is_some_and(|p| parse_appended_bundle(p).is_ok());
        let runs_from_install_dir = exe
            .as_deref()
            .and_then(Path::parent)
            .zip(read_uninstall_install_location())
            .is_some_and(|(exe_dir, installed)| paths_refer_same_file(exe_dir, &installed));
        if forced_uninstall_mode(&exe_name, has_payload, runs_from_install_dir, opts.silent) {
            opts.uninstall = true;
        }
    }
    let existing_install = read_uninstall_install_location().is_some();

    if opts.silent {
        let res = if opts.uninstall {
            let dir = resolve_uninstall_target_dir(opts.install_dir.clone());
            perform_uninstall(&dir, |_, _| {})
        } else {
            let cfg = InstallConfig {
                install_dir: opts.install_dir.clone().unwrap_or_else(default_install_dir),
                create_desktop_shortcut: !opts.no_shortcuts,
                create_start_menu_shortcuts: !opts.no_shortcuts,
                autostart_app: autostart_choice(
                    opts.no_autostart,
                    existing_install,
                    autostart_is_registered(),
                    true,
                ),
                launch_app: !opts.no_launch,
                portable_test: opts.portable_test,
            };
            perform_install(&cfg, |_, _| {}).map(|_| ())
        };
        if let Err(e) = res {
            eprintln!("LumaClipSetup error: {e:#}");
            std::process::exit(1);
        }
        return;
    }

    if let Err(e) = validate_embedded_payloads() {
        show_message_box(
            None,
            "LumaClip Setup Error",
            &format!("{e:#}"),
            MB_OK.0 | MB_ICONERROR.0,
        );
        std::process::exit(1);
    }

    if let Err(e) = run_gui(&opts) {
        show_message_box(
            None,
            "LumaClip Setup Error",
            &format!("{e:#}"),
            MB_OK.0 | MB_ICONERROR.0,
        );
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The icon file is shared with the app. The installer window takes its picture from
    /// it, and Windows takes the sizes for the taskbar, the Start menu and shortcuts.
    #[test]
    fn the_app_icon_holds_the_sizes_windows_asks_for_and_loads() {
        let count = u16::from_le_bytes([PAYLOAD_ICON[4], PAYLOAD_ICON[5]]) as usize;
        let widths: Vec<u32> = (0..count)
            .map(|i| match PAYLOAD_ICON[6 + i * 16] {
                0 => 256,
                w => w as u32,
            })
            .collect();
        for wanted in [16, 24, 32, 48, 256] {
            assert!(widths.contains(&wanted), "no {wanted} px picture in icon.ico: {widths:?}");
        }
        for px in [16, 32, 256] {
            let icon = load_embedded_icon(px);
            assert!(!icon.is_invalid() && !icon.0.is_null(), "the {px} px picture did not load");
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }

    #[test]
    fn install_dir_is_made_safe_for_the_dll_cleanup() {
        let root = std::env::temp_dir().join(format!("lumaclip_inst_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);

        // A folder that holds other things gets its own LumaClip subfolder.
        let games = root.join("Games");
        fs::create_dir_all(&games).unwrap();
        fs::write(games.join("other.dll"), b"x").unwrap();
        assert_eq!(normalize_install_dir(&games), games.join("LumaClip"));

        // An empty folder, a new folder, a folder named LumaClip and a previous install are
        // used as they are.
        let empty = root.join("Empty");
        fs::create_dir_all(&empty).unwrap();
        assert_eq!(normalize_install_dir(&empty), empty);
        assert_eq!(normalize_install_dir(&root.join("New")), root.join("New"));
        let named = root.join("LumaClip");
        fs::create_dir_all(named.join("LumaClip")).unwrap(); // app data lives in here
        assert_eq!(normalize_install_dir(&named), named);
        let previous = root.join("Apps");
        fs::create_dir_all(&previous).unwrap();
        fs::write(previous.join(APP_EXE_NAME), b"x").unwrap();
        assert_eq!(normalize_install_dir(&previous), previous);
        // An install from before the rename is upgraded in place, not nested.
        let legacy = root.join("OldApps");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join(LEGACY_STUDIO_EXE_NAME), b"x").unwrap();
        assert_eq!(normalize_install_dir(&legacy), legacy);

        // Relative input becomes absolute.
        assert!(normalize_install_dir(Path::new("some_relative_dir")).is_absolute());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn only_the_ffmpeg_notices_may_be_non_executables_in_the_payload() {
        assert!(is_safe_bundle_entry_name("FFMPEG-LICENSE.txt"));
        assert!(is_safe_bundle_entry_name("ffmpeg-readme.TXT"));
        assert!(is_safe_bundle_entry_name("avcodec-62.dll"));
        assert!(!is_safe_bundle_entry_name("notes.txt"));
        assert!(!is_safe_bundle_entry_name("run.bat"));
        assert!(!is_safe_bundle_entry_name("..\\FFMPEG-LICENSE.txt"));
    }

    #[test]
    fn the_uninstaller_never_opens_as_an_installer() {
        // Double-clicked in the install folder, or copied elsewhere under its own name.
        assert!(forced_uninstall_mode("LumaClipUninstaller.exe", false, true, false));
        assert!(forced_uninstall_mode("lumaclipuninstaller.EXE", false, false, false));
        // A payload-less copy under another name, inside the install folder.
        assert!(forced_uninstall_mode("copy.exe", false, true, false));
    }

    #[test]
    fn a_damaged_installer_never_turns_into_an_uninstaller() {
        // Truncated download run from Downloads while LumaClip is installed: it must reach
        // the installer's "damaged" error, not remove the installation.
        assert!(!forced_uninstall_mode("LumaClipSetup.exe", false, false, false));
        assert!(!forced_uninstall_mode("Setup (1).exe", false, false, false));
        // Never in silent mode, whatever the name or place.
        assert!(!forced_uninstall_mode("LumaClipUninstaller.exe", false, true, true));
        assert!(!forced_uninstall_mode("LumaClipSetup.exe", false, true, true));
        // An intact installer is an installer, even if someone renamed it.
        assert!(!forced_uninstall_mode("LumaClipSetup.exe", true, true, false));
        assert!(!forced_uninstall_mode("LumaClipUninstaller.exe", true, true, false));
    }

    #[test]
    fn an_upgrade_keeps_the_current_autostart_choice() {
        // First install: the installer's own default.
        assert!(autostart_choice(false, false, false, true));
        assert!(!autostart_choice(false, false, false, false));
        // Upgrade: whatever is set now, regardless of the default.
        assert!(autostart_choice(false, true, true, false));
        assert!(!autostart_choice(false, true, false, true));
        // --no-autostart always wins.
        assert!(!autostart_choice(true, true, true, true));
    }

    unsafe extern "system" fn stand_in_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    /// A window like LumaClip's tray window, under a class name of its own so that the
    /// test can never reach a LumaClip that is really running. Sends its handle when it
    /// is up, and at the end whether the request to quit arrived.
    fn tray_stand_in(
        class_name: String,
        accepts_quit: bool,
    ) -> (isize, std::sync::mpsc::Receiver<bool>) {
        use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, SetPropW};
        let (up_tx, up_rx) = std::sync::mpsc::channel();
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || unsafe {
            let class = to_wide(&class_name);
            let hinst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(stand_in_wnd_proc),
                hInstance: hinst,
                lpszClassName: PCWSTR(class.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                Default::default(),
                PCWSTR(class.as_ptr()),
                w!("stand-in"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                hinst,
                None,
            )
            .unwrap();
            if accepts_quit {
                SetPropW(hwnd, ACCEPTS_QUIT_PROP, HANDLE(1 as *mut c_void)).unwrap();
            }
            let quit = RegisterWindowMessageW(QUIT_MSG_NAME);
            up_tx.send(hwnd.0 as isize).unwrap();
            let mut msg = MSG::default();
            let mut seen = false;
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == quit {
                    seen = true;
                    break;
                }
                if msg.message == WM_APP + 99 {
                    break; // the test is done with this window
                }
                DispatchMessageW(&msg);
            }
            let _ = DestroyWindow(hwnd);
            seen_tx.send(seen).unwrap();
        });
        (up_rx.recv().unwrap(), seen_rx)
    }

    #[test]
    fn a_running_lumaclip_is_asked_to_quit_only_if_it_understands_the_request() {
        let wait = Duration::from_secs(10);
        // One that understands: asked, and the request arrives in its message loop.
        let class = format!("LumaClipTestTrayNew{}", std::process::id());
        let (_hwnd, seen) = tray_stand_in(class.clone(), true);
        let wide = to_wide(&class);
        assert_eq!(
            request_graceful_quit(PCWSTR(wide.as_ptr())),
            Some(std::process::id()),
            "the process that owns the window is the one to wait for"
        );
        assert!(seen.recv_timeout(wait).unwrap(), "the request did not arrive");

        // An older one (the window, but not the property): not asked, nothing is posted.
        let class = format!("LumaClipTestTrayOld{}", std::process::id());
        let (hwnd, seen) = tray_stand_in(class.clone(), false);
        let wide = to_wide(&class);
        assert_eq!(request_graceful_quit(PCWSTR(wide.as_ptr())), None);
        unsafe {
            PostMessageW(HWND(hwnd as *mut c_void), WM_APP + 99, WPARAM(0), LPARAM(0)).unwrap();
        }
        assert!(!seen.recv_timeout(wait).unwrap(), "a request was posted to it");

        // None running at all.
        let wide = to_wide(&format!("LumaClipTestTrayNone{}", std::process::id()));
        assert_eq!(request_graceful_quit(PCWSTR(wide.as_ptr())), None);
    }

    #[test]
    fn self_delete_command_names_no_path() {
        let cmd = self_delete_command(false, 600);
        assert!(cmd.starts_with("/V:ON /C for /L %i in (1,1,600) do @("), "{cmd}");
        assert!(cmd.contains(r#"del /F /Q "!LUMACLIP_REMOVE!" 2>nul"#), "{cmd}");
        assert!(cmd.ends_with(r#"if not exist "!LUMACLIP_REMOVE!" exit)"#), "{cmd}");
        let cmd = self_delete_command(true, 3);
        assert!(cmd.contains("(1,1,3) do @("), "{cmd}");
        assert!(
            cmd.ends_with(r#"if not exist "!LUMACLIP_REMOVE!" (rmdir "!LUMACLIP_REMOVE_DIR!" 2>nul & exit))"#),
            "{cmd}"
        );
        assert!(!cmd.contains("/S"), "the folder is never emptied: {cmd}");
    }

    /// Runs the real helper (`cmd`), on files in the temp folder.
    #[test]
    fn self_delete_removes_a_target_whose_path_cmd_would_rewrite() {
        let root = std::env::temp_dir().join(format!("lumaclip_selfdel_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        // Every character here is allowed in a Windows folder name and means something
        // to cmd: the loop variable, an environment variable, delayed expansion, command
        // separators, the brackets of the loop body, the escape character.
        let odd = root.join("odd %i %TEMP% !x! & (x86) ^ 100%");
        fs::create_dir_all(&odd).unwrap();
        let exe = odd.join("u %i.exe");
        fs::write(&exe, b"x").unwrap();
        fs::write(odd.join("other.txt"), b"x").unwrap();

        // The uninstaller's own file while other files remain: only that file goes.
        self_delete_helper(&exe, None, 5).status().unwrap();
        assert!(!exe.exists(), "the file was not removed");
        assert!(odd.join("other.txt").exists(), "nothing else was touched");

        // Only the uninstaller remains: it goes, then the empty folder, and nothing next
        // to that.
        fs::write(&exe, b"x").unwrap();
        fs::remove_file(odd.join("other.txt")).unwrap();
        fs::write(root.join("neighbour.txt"), b"x").unwrap();
        self_delete_helper(&exe, Some(&odd), 5).status().unwrap();
        assert!(!odd.exists(), "the folder was not removed");
        assert!(root.join("neighbour.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    /// What the helper is for: the uninstaller's file cannot be deleted while it runs.
    #[test]
    fn self_delete_waits_for_a_file_that_is_in_use_and_spares_what_was_put_next_to_it() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = std::env::temp_dir().join(format!("lumaclip_selfwait_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("LumaClip");
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("Uninstall LumaClip.exe");
        fs::write(&exe, b"x").unwrap();

        const FILE_SHARE_READ: u32 = 1; // no FILE_SHARE_DELETE, like a running program
        let running = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&exe)
            .unwrap();
        let mut helper = self_delete_helper(&exe, Some(&dir), 30).spawn().unwrap();
        // While the "uninstaller" still runs, LumaClip is installed into the folder again.
        std::thread::sleep(Duration::from_millis(2500));
        assert!(exe.exists(), "it cannot be deleted while it is in use");
        assert!(helper.try_wait().unwrap().is_none(), "the helper keeps trying");
        fs::write(dir.join("LumaClip.exe"), b"new install").unwrap();
        drop(running);

        helper.wait().unwrap();
        assert!(!exe.exists(), "deleted once it was no longer in use");
        assert_eq!(
            fs::read(dir.join("LumaClip.exe")).unwrap(),
            b"new install",
            "the folder is not empty, so it and its other files stay"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_install_folder_box_is_read_as_the_folder_that_will_be_used() {
        let root = std::env::temp_dir().join(format!("lumaclip_dirbox_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let games = root.join("My Games");
        fs::create_dir_all(&games).unwrap();
        fs::write(games.join("other.dll"), b"x").unwrap();

        // Spaces and the quotes of a path pasted from Explorer are dropped; a folder that
        // holds other things is shown with the subfolder it will get.
        let typed = format!("  \"{}\"  ", games.display());
        assert_eq!(install_dir_from_text(&typed), games.join("LumaClip"));
        // Reading the box again once it shows that folder changes nothing.
        let shown = install_dir_from_text(&typed).to_string_lossy().into_owned();
        assert_eq!(install_dir_from_text(&shown), games.join("LumaClip"));
        // A new folder is used as typed. Nothing typed stays nothing.
        assert_eq!(install_dir_from_text(&root.join("New").to_string_lossy()), root.join("New"));
        assert_eq!(install_dir_from_text("  \"\" "), PathBuf::new());
        assert_eq!(install_dir_from_text(""), PathBuf::new());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cli_parses_silent_and_custom_dir() {
        let opts = parse_cli_args([
            "LumaClipSetup.exe",
            "/S",
            "--dir",
            r"D:\Apps\LumaClip",
            "--no-autostart",
            "--no-launch",
            "--portable-test",
        ])
        .unwrap();
        assert!(opts.silent);
        assert!(!opts.uninstall);
        assert_eq!(opts.install_dir, Some(PathBuf::from(r"D:\Apps\LumaClip")));
        assert!(opts.no_autostart);
        assert!(opts.no_launch);
        assert!(opts.portable_test);
    }

    #[test]
    fn cli_parses_uninstall_and_dir_equals() {
        let opts = parse_cli_args([
            "LumaClipUninstaller.exe",
            "--uninstall",
            "--silent",
            r"--dir=C:\Custom\LumaClip",
        ])
        .unwrap();
        assert!(opts.silent);
        assert!(opts.uninstall);
        assert_eq!(opts.install_dir, Some(PathBuf::from(r"C:\Custom\LumaClip")));
    }

    #[test]
    fn cli_parses_help_and_rejects_missing_dir_arg() {
        let help = parse_cli_args(["LumaClipSetup.exe", "/?"]).unwrap();
        assert!(help.help);

        let err = parse_cli_args(["LumaClipSetup.exe", "--dir"]).unwrap_err();
        assert!(err.to_string().contains("Missing path"));
    }

    #[test]
    fn default_install_dir_prefers_local_appdata() {
        let p = default_install_dir_from(
            Some(r"C:\Users\Tester\AppData\Local"),
            Some(r"C:\Users\Tester"),
        );
        assert_eq!(p, PathBuf::from(r"C:\Users\Tester\AppData\Local\LumaClip"));

        let fallback = default_install_dir_from(None, Some(r"C:\Users\Tester"));
        assert_eq!(
            fallback,
            PathBuf::from(r"C:\Users\Tester\AppData\Local\LumaClip")
        );
    }

    #[test]
    fn install_paths_and_registry_strings_are_consistent() {
        let paths = InstallPaths::from_roots(
            PathBuf::from(r"C:\Apps\LumaClip"),
            Some(r"C:\Users\Tester"),
            Some(r"C:\Users\Tester\AppData\Roaming"),
        );
        assert_eq!(
            paths.app_exe,
            PathBuf::from(r"C:\Apps\LumaClip\LumaClip.exe")
        );
        assert_eq!(
            paths.ffmpeg_exe,
            PathBuf::from(r"C:\Apps\LumaClip\ffmpeg.exe")
        );
        assert_eq!(
            paths.ffprobe_exe,
            PathBuf::from(r"C:\Apps\LumaClip\ffprobe.exe")
        );
        assert_eq!(
            paths.uninstaller_exe,
            PathBuf::from(r"C:\Apps\LumaClip\LumaClipUninstaller.exe")
        );
        assert_eq!(
            paths.desktop_shortcut,
            Some(PathBuf::from(r"C:\Users\Tester\Desktop\LumaClip.lnk"))
        );
        assert_eq!(
            paths.start_menu_app_shortcut,
            Some(PathBuf::from(
                r"C:\Users\Tester\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\LumaClip\LumaClip.lnk"
            ))
        );
        assert_eq!(
            paths.start_menu_uninstall_shortcut,
            Some(PathBuf::from(
                r"C:\Users\Tester\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\LumaClip\Uninstall LumaClip.lnk"
            ))
        );

        assert_eq!(
            autostart_command_line(&paths.app_exe),
            r#""C:\Apps\LumaClip\LumaClip.exe" --minimized"#
        );
        assert_eq!(
            uninstall_command_line(&paths.uninstaller_exe),
            r#""C:\Apps\LumaClip\LumaClipUninstaller.exe" --uninstall"#
        );
        assert_eq!(
            quiet_uninstall_command_line(&paths.uninstaller_exe),
            r#""C:\Apps\LumaClip\LumaClipUninstaller.exe" --uninstall /S"#
        );

        let entry = build_uninstall_entry(&paths, 2_097_152);
        assert_eq!(entry.display_name, "LumaClip");
        // Taken from the crate version, so Settings > Apps shows the real release.
        assert_eq!(entry.display_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(entry.publisher, "LumaClip");
        assert_eq!(entry.install_location, r"C:\Apps\LumaClip");
        assert_eq!(entry.display_icon, r"C:\Apps\LumaClip\LumaClip.exe,0");
        assert_eq!(entry.estimated_size_kb, 2048);
    }

    #[test]
    fn embedded_payloads_are_valid_pe_and_ico() {
        validate_embedded_payloads().expect("embedded icon payload must be valid");
    }

    #[test]
    fn appended_deflate_bundle_roundtrips_and_writes_clean_uninstaller_stub() {
        use flate2::{write::DeflateEncoder, Compression};

        let tmp_dir = std::env::temp_dir().join(format!(
            "lumaclip_bundle_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();

        let stub_bytes = b"MZ_STUB_HEADER_BYTES";
        let mut files: Vec<(&str, Vec<u8>)> = Vec::new();
        for name in ["LumaClip.exe", "ffmpeg.exe", "ffprobe.exe", "avcodec-62.dll"] {
            let mut data = b"MZ".to_vec();
            data.extend(vec![name.as_bytes()[0]; 1500]);
            files.push((name, data));
        }

        // Build minimal PKZIP with DEFLATE entries
        let mut zip = Vec::new();
        let mut cd = Vec::new();
        for (name, plain) in &files {
            let lfh_offset = zip.len() as u32;
            let crc = crc32fast::hash(plain);
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(plain).unwrap();
            let comp = enc.finish().unwrap();

            // Local File Header
            zip.extend_from_slice(b"PK\x03\x04");
            zip.extend_from_slice(&20u16.to_le_bytes());
            zip.extend_from_slice(&0u16.to_le_bytes());
            zip.extend_from_slice(&8u16.to_le_bytes());
            zip.extend_from_slice(&0u16.to_le_bytes());
            zip.extend_from_slice(&0u16.to_le_bytes());
            zip.extend_from_slice(&crc.to_le_bytes());
            zip.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            zip.extend_from_slice(&(plain.len() as u32).to_le_bytes());
            zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
            zip.extend_from_slice(&0u16.to_le_bytes());
            zip.extend_from_slice(name.as_bytes());
            zip.extend_from_slice(&comp);

            // Central Directory Header
            cd.extend_from_slice(b"PK\x01\x02");
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&8u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(plain.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&lfh_offset.to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }
        let cd_off = zip.len() as u32;
        let cd_sz = cd.len() as u32;
        zip.extend_from_slice(&cd);
        zip.extend_from_slice(b"PK\x05\x06");
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&(files.len() as u16).to_le_bytes());
        zip.extend_from_slice(&(files.len() as u16).to_le_bytes());
        zip.extend_from_slice(&cd_sz.to_le_bytes());
        zip.extend_from_slice(&cd_off.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());

        let pkg_path = tmp_dir.join("Setup.exe");
        let mut pkg = Vec::new();
        pkg.extend_from_slice(stub_bytes);
        pkg.extend_from_slice(&zip);
        pkg.extend_from_slice(&(stub_bytes.len() as u64).to_le_bytes());
        pkg.extend_from_slice(&(zip.len() as u64).to_le_bytes());
        pkg.extend_from_slice(BUNDLE_TRAILER_MAGIC);
        fs::write(&pkg_path, &pkg).unwrap();

        let parsed = parse_appended_bundle(&pkg_path).unwrap();
        assert_eq!(parsed.zip_offset, stub_bytes.len() as u64);
        assert_eq!(parsed.entries.len(), 4);

        for ((name, expected), entry) in files.iter().zip(parsed.entries.iter()) {
            let dest = tmp_dir.join(format!("out_{name}"));
            extract_bundle_entry(&pkg_path, parsed.zip_offset, entry, &dest).unwrap();
            assert_eq!(fs::read(&dest).unwrap(), *expected);
        }

        let uninst = tmp_dir.join("Uninstaller.exe");
        write_uninstaller_stub(&pkg_path, parsed.zip_offset, &uninst).unwrap();
        assert_eq!(fs::read(&uninst).unwrap(), stub_bytes);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn is_path_inside_dir_checks_directory_boundary() {
        assert!(is_path_inside_dir(
            Path::new(r"C:\Apps\LumaClip\LumaClipUninstaller.exe"),
            Path::new(r"C:\Apps\LumaClip")
        ));
        assert!(!is_path_inside_dir(
            Path::new(r"C:\Apps\LumaClipOther\LumaClipUninstaller.exe"),
            Path::new(r"C:\Apps\LumaClip")
        ));
    }

    #[test]
    fn create_shortcut_creates_valid_lnk_in_temp_dir() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "lumaclip_lnk_test_{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&tmp_dir);
        let lnk_path = tmp_dir.join("LumaClip.lnk");
        let self_exe = std::env::current_exe().unwrap();

        create_shortcut(
            &lnk_path,
            &self_exe,
            "--uninstall",
            &tmp_dir,
            "LumaClip Test Shortcut",
            &self_exe,
        )
        .expect("IShellLinkW shortcut creation must succeed");

        let bytes = fs::read(&lnk_path).expect("shortcut file must exist");
        assert!(bytes.len() > 76, "LNK file should contain shell link header");
        // Shell Link Header size = 0x0000004C (76)
        assert_eq!(&bytes[0..4], &[0x4C, 0x00, 0x00, 0x00]);

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
