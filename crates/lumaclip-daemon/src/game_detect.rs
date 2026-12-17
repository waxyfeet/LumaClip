use lumaclip_core::PrivacyGuardConfig;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, BOOL, ERROR_BAD_LENGTH, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, GetLongPathNameW, VerQueryValueW,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, MODULEENTRY32W, TH32CS_SNAPMODULE,
    TH32CS_SNAPMODULE32,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowLongW, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, GWL_EXSTYLE, GWL_STYLE,
    WS_CAPTION, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

const NON_GAME_EXES: &[&str] = &[
    // OS / Shell / System Utilities
    "explorer.exe",
    "searchhost.exe",
    "shellexperiencehost.exe",
    "startmenuexperiencehost.exe",
    "applicationframehost.exe",
    "systemsettings.exe",
    "textinputhost.exe",
    "lockapp.exe",
    "taskmgr.exe",
    "dwm.exe",
    "mmc.exe",
    "regedit.exe",
    "msiexec.exe",
    "snippingtool.exe",
    // Browsers
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "vivaldi.exe",
    "zen.exe",
    // Game Launchers & Storefronts
    "steam.exe",
    "steamwebhelper.exe",
    "epicgameslauncher.exe",
    "eadesktop.exe",
    "battle.net.exe",
    "riotclientservices.exe",
    "riotclientux.exe",
    "ubisoftconnect.exe",
    "upc.exe",
    "galaxyclient.exe",
    "xboxpcapp.exe",
    // Chat / Collaboration / Productivity / IDEs / Terminals
    "discord.exe",
    "discordptb.exe",
    "discordcanary.exe",
    "teams.exe",
    "ms-teams.exe",
    "slack.exe",
    "code.exe",
    "devenv.exe",
    "rustrover64.exe",
    "antigravity.exe",
    "notepad.exe",
    "notepad++.exe",
    "windowsterminal.exe",
    "pwsh.exe",
    "powershell.exe",
    "cmd.exe",
    // Media / Recording / Overlays / Utilities / IDEs / Terminals / LumaClip
    "spotify.exe",
    "applemusic.exe",
    "vlc.exe",
    "mpv.exe",
    "obs64.exe",
    "obs32.exe",
    "nvidia overlay.exe",
    "nvidia app.exe",
    "nvidia share.exe",
    "nvcontainer.exe",
    "sharex.exe",
    "handbrake.exe",
    "ffmpeg.exe",
    "ffplay.exe",
    "zoom.exe",
    "phoneexperiencehost.exe",
    "widgets.exe",
    "conhost.exe",
    "openconsole.exe",
    "wt.exe",
    "cursor.exe",
    "windsurf.exe",
    "rider64.exe",
    "clion64.exe",
    "idea64.exe",
    "pycharm64.exe",
    "sublimetext.exe",
    "sublime_text.exe",
    // Lives under "\\Epic Games\\UE_5.x\\", which the game-path markers match.
    "unrealeditor.exe",
    "wezterm-gui.exe",
    "alacritty.exe",
    "kitty.exe",
    "googledrivefs.exe",
    "onedrive.exe",
    "dropbox.exe",
    "everything.exe",
    "notion.exe",
    "obsidian.exe",
    "powertoys.exe",
    "powertoys.settings.exe",
    "lghub.exe",
    "lghub_agent.exe",
    "icue.exe",
    "msiafterburner.exe",
    "rtss.exe",
    "hwinfo64.exe",
    "translucenttb.exe",
    "wallpaper32.exe",
    "wallpaper64.exe",
    "lumaclip.exe",
    "lumaclip-studio.exe",
    "lumaclip-daemon.exe",
    "lumaclipsetup.exe",
    "lumaclipuninstaller.exe",
    // Audio / Peripherals / Streaming / Creative Apps
    "wavelink.exe",
    "wavelinkse.exe",
    "streamdeck.exe",
    "elgatocamerahub.exe",
    "elgatocontrolcenter.exe",
    "steelseriesgg.exe",
    "steelseriesggclient.exe",
    "steelseriesengine.exe",
    "steelseriessonar.exe",
    "razer synapse 3.exe",
    "razersynapse.exe",
    "razerappengine.exe",
    "razercortex.exe",
    "goxlr app.exe",
    "goxlrapp.exe",
    "voicemeeter.exe",
    "voicemeeterpro.exe",
    "voicemeeter8.exe",
    "voicemeeter8x64.exe",
    "nvidia broadcast.exe",
    "armourycrate.exe",
    "armourycrate.usersessionhelper.exe",
    "nzxt cam.exe",
    "signalrgb.exe",
    "openrgb.exe",
    "fancontrol.exe",
    "eartrumpet.exe",
    "sonos.exe",
    "audacity.exe",
    "davinci resolve.exe",
    "resolve.exe",
    "premiere pro.exe",
    "adobe premiere pro.exe",
    "afterfx.exe",
    "photoshop.exe",
    "blender.exe",
    "figma.exe",
    "teamspeak.exe",
    "ts3client_win64.exe",
    "mumble.exe",
    "medal.exe",
    "medalencoder.exe",
    "overwolf.exe",
    "playnite.desktopapp.exe",
    "playnite.fullscreenapp.exe",
    "streamlabs obs.exe",
];

const KNOWN_GAME_PATH_MARKERS: &[&str] = &[
    "\\steamapps\\common\\",
    "\\epic games\\",
    "\\xboxgames\\",
    "\\riot games\\",
    "\\gog galaxy\\games\\",
    "\\gog games\\",
    "\\gog\\",
    "\\ea games\\",
    "\\origin games\\",
    "\\ubisoft\\",
    "\\battle.net\\",
    "\\rockstar games\\",
    "\\amazon games\\",
    "\\hoyoplay\\",
];

const DESKTOP_UI_FRAMEWORK_NAMES: &[&str] = &[
    "qt5core.dll",
    "qt5gui.dll",
    "qt5widgets.dll",
    "qt5qml.dll",
    "qt6core.dll",
    "qt6gui.dll",
    "qt6widgets.dll",
    "qt6qml.dll",
    "libcef.dll",
    "webview2loader.dll",
    "msedgewebview2.exe",
    "embeddedbrowserwebview.dll",
    "electron.exe",
    "presentationframework.dll",
    "presentationframework.ni.dll",
    "presentationcore.dll",
    "presentationcore.ni.dll",
    "wpfgfx_v0400.dll",
    "wpfgfx_cor3.dll",
];

#[derive(Debug, Clone)]
pub struct ForegroundWindowInfo {
    pub hwnd_raw: isize,
    pub pid: u32,
    pub exe_name: String,
    pub full_path: Option<String>,
    pub window_title: String,
    pub is_likely_game: bool,
    pub is_privacy_blocked: bool,
}

/// Inspects the current foreground window and, if the foreground is LumaClip itself or a
/// non-game application, falls back to top-to-bottom `EnumWindows` Z-order scanning so
/// launching LumaClip mid-game immediately detects already-running games.
/// The user's per-executable overrides for automatic game detection.
#[derive(Debug, Clone, Copy)]
pub struct GameLists<'a> {
    /// `video.ignored_game_executables`: never treat as a game.
    pub ignored: &'a [String],
    /// `video.forced_game_executables`: always treat as a game.
    pub forced: &'a [String],
}

pub fn find_active_game_window(
    privacy: &PrivacyGuardConfig,
    lists: GameLists<'_>,
) -> Option<ForegroundWindowInfo> {
    let fg = inspect_foreground_window(privacy, lists);
    if let Some(ref info) = fg {
        if info.is_privacy_blocked || info.is_likely_game {
            return fg;
        }
    }

    if let Some(z_game) = find_top_z_order_game_window(privacy, lists) {
        return Some(z_game);
    }

    fg
}

pub fn inspect_foreground_window(
    privacy: &PrivacyGuardConfig,
    lists: GameLists<'_>,
) -> Option<ForegroundWindowInfo> {
    unsafe {
        let hwnd = GetForegroundWindow();
        inspect_window_hwnd(hwnd, privacy, lists, false)
    }
}

unsafe fn inspect_window_hwnd(
    hwnd: HWND,
    privacy: &PrivacyGuardConfig,
    lists: GameLists<'_>,
    require_title_and_non_toolwindow: bool,
) -> Option<ForegroundWindowInfo> {
    if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return None;
    }

    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if require_title_and_non_toolwindow && (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return None;
    }

    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 || pid == std::process::id() {
        return None;
    }

    let full_path = query_process_image_path(pid);
    let exe_name = full_path
        .as_deref()
        .and_then(|p| Path::new(p).file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| UNKNOWN_EXE_NAME.into());

    let (w, h, is_fullscreen_coverage) = query_window_geometry_and_coverage(hwnd);
    let known_game_path = full_path.as_deref().is_some_and(is_known_game_path);
    let is_overlay_style = is_overlay_window_style(ex_style, known_game_path);
    let is_ignored = is_user_ignored_exe(&exe_name, full_path.as_deref(), lists.ignored);
    // "Always treat as a game" beats every automatic heuristic, but never the ignore list.
    let is_forced =
        !is_ignored && is_user_forced_exe(&exe_name, full_path.as_deref(), lists.forced);
    let non_game_candidate = !is_forced
        && (is_non_game_exe(&exe_name)
            || is_ignored
            || full_path.as_deref().is_some_and(is_system_app_path)
            || is_overlay_style
            || (!is_fullscreen_coverage && !known_game_path));

    // In background EnumWindows Z-order scans, skip non-candidates before SendMessage(WM_GETTEXT) or toolhelp snapshots.
    if require_title_and_non_toolwindow && non_game_candidate {
        return None;
    }

    let mut title_buf = [0u16; 512];
    let tlen = GetWindowTextW(hwnd, &mut title_buf) as usize;
    let window_title = String::from_utf16_lossy(&title_buf[..tlen]);

    if require_title_and_non_toolwindow && window_title.trim().is_empty() {
        return None;
    }

    let is_privacy_blocked = is_privacy_blocked_window(privacy, &exe_name, &window_title);
    let is_ui_framework = !is_privacy_blocked
        && !non_game_candidate
        && !is_forced
        && cached_desktop_ui_framework(pid, full_path.as_deref());

    let is_likely_game = classify_likely_game(
        &exe_name,
        full_path.as_deref(),
        &window_title,
        w,
        h,
        is_fullscreen_coverage,
        is_ui_framework,
        is_overlay_style,
        is_privacy_blocked,
        lists.ignored,
        lists.forced,
    );

    Some(ForegroundWindowInfo {
        hwnd_raw: hwnd.0 as isize,
        pid,
        exe_name,
        full_path,
        window_title,
        is_likely_game,
        is_privacy_blocked,
    })
}

struct EnumGameSearch<'a> {
    privacy: &'a PrivacyGuardConfig,
    lists: GameLists<'a>,
    found: Option<ForegroundWindowInfo>,
}

unsafe extern "system" fn enum_game_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam.0 as *mut EnumGameSearch<'_>);
    if let Some(info) = inspect_window_hwnd(hwnd, state.privacy, state.lists, true) {
        if info.is_likely_game && !info.is_privacy_blocked {
            state.found = Some(info);
            return BOOL(0);
        }
    }
    BOOL(1)
}

fn find_top_z_order_game_window(
    privacy: &PrivacyGuardConfig,
    lists: GameLists<'_>,
) -> Option<ForegroundWindowInfo> {
    let mut state = EnumGameSearch {
        privacy,
        lists,
        found: None,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_game_window_proc),
            LPARAM(&mut state as *mut EnumGameSearch<'_> as isize),
        );
    }
    state.found
}

pub fn is_window_still_alive(hwnd_raw: isize) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    unsafe { IsWindow(HWND(hwnd_raw as *mut _)).as_bool() }
}

pub fn is_overlay_window_style(ex_style: u32, known_game_path: bool) -> bool {
    let overlay_bits = WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0;
    if (ex_style & overlay_bits) != 0 {
        return true;
    }
    // Real flip-model D3D games rarely run with WS_EX_LAYERED; allow only if explicitly inside a game library path.
    !known_game_path && (ex_style & WS_EX_LAYERED.0) != 0
}

fn is_generic_exe_base(base_lower: &str) -> bool {
    matches!(
        base_lower,
        "ue4game"
            | "ue5game"
            | "game"
            | "client"
            | "server"
            | "launcher"
            | "shipping"
            | "gamelaunchhelper"
    )
}

fn has_build_or_telemetry_junk(candidate: &str) -> bool {
    let lower = candidate.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        " fps",
        "fps ",
        "fps)",
        "fps]",
        "ms/frame",
        "ms_frame",
        "draws/frame",
        "draws_frame",
        "frametime",
        "frame time",
        "draw calls",
        "win64",
        "win32",
        "wingdk",
        "shipping",
        "development",
        "debuggame",
        "ue4game",
        "ue5game",
        "bootstrap",
    ];
    PATTERNS.iter().any(|pat| lower.contains(pat))
}

fn is_usable_window_title(window_title: &str, exe_name: &str) -> bool {
    let trimmed = window_title.trim();
    if trimmed.len() < 2 || trimmed.len() > 64 {
        return false;
    }
    if !trimmed.bytes().any(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    if has_build_or_telemetry_junk(trimmed) {
        return false;
    }
    let exe_stem = Path::new(exe_name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !exe_stem.is_empty()
        && trimmed.eq_ignore_ascii_case(&exe_stem)
        && (is_generic_exe_base(&exe_stem.to_ascii_lowercase())
            || has_build_or_telemetry_junk(&exe_stem))
    {
        return false;
    }
    true
}

fn is_plausible_metadata_title(candidate: &str, exe_name: &str) -> bool {
    let trimmed = candidate.trim();
    if trimmed.len() < 2 || trimmed.len() > 64 {
        return false;
    }
    if !trimmed.bytes().any(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    if has_build_or_telemetry_junk(trimmed) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "unreal engine" | "unrealengine" | "unity" | "unity player" | "game"
    ) {
        return false;
    }
    let exe_stem = Path::new(exe_name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !exe_stem.is_empty() && trimmed.eq_ignore_ascii_case(&exe_stem) {
        return false;
    }
    true
}

fn strip_build_suffixes(mut name: String) -> String {
    const SUFFIXES: &[&str] = &[
        "win64",
        "win32",
        "wingdk",
        "x64",
        "x86",
        "shipping",
        "development",
        "debuggame",
        "debug",
        "test",
    ];
    loop {
        let lower = name.to_ascii_lowercase();
        let mut stripped = false;
        for suf in SUFFIXES {
            if lower.ends_with(suf) && lower.len() > suf.len() {
                let prefix_end = lower.len() - suf.len();
                let sep = name.as_bytes()[prefix_end - 1];
                if matches!(sep, b'-' | b'_' | b'.' | b' ') {
                    name.truncate(prefix_end - 1);
                    stripped = true;
                    break;
                }
            }
        }
        if !stripped || name.is_empty() {
            break;
        }
    }
    name
}

fn split_camel_and_digits(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 {
            let prev = chars[i - 1];
            let next = chars.get(i + 1).copied();
            let boundary = (prev.is_ascii_lowercase() && c.is_ascii_uppercase())
                || (prev.is_ascii_digit() && c.is_ascii_uppercase())
                || (prev.is_ascii_uppercase()
                    && c.is_ascii_uppercase()
                    && next.is_some_and(|n| n.is_ascii_lowercase()))
                || (prev.is_ascii_alphabetic() && c.is_ascii_digit());
            if boundary && !out.ends_with(' ') {
                out.push(' ');
            }
        }
        out.push(c);
    }
    out
}

pub fn prettify_game_name(exe_name: &str, full_path: Option<&str>) -> String {
    let mut base = Path::new(exe_name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if base.is_empty() {
        if let Some(p) = full_path {
            base = Path::new(p)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
    }
    if base.is_empty() {
        return "Desktop".into();
    }

    base = strip_build_suffixes(base);

    if let Some(path) = full_path {
        if is_generic_exe_base(&base.to_ascii_lowercase()) {
            let normalized = path.replace('\\', "/");
            let segs: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
            for i in (1..segs.len()).rev() {
                if segs[i].eq_ignore_ascii_case("binaries") {
                    base = segs[i - 1].to_string();
                    break;
                }
            }
            if is_generic_exe_base(&base.to_ascii_lowercase()) && segs.len() >= 2 {
                base = segs[segs.len() - 2].to_string();
            }
        }
    }

    let spaced: String = base
        .chars()
        .map(|c| if matches!(c, '-' | '_' | '.') { ' ' } else { c })
        .collect();
    let split = split_camel_and_digits(&spaced);
    let cleaned = split.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        "Desktop".into()
    } else {
        cleaned
    }
}

fn extract_acf_field(acf: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\"", key.to_ascii_lowercase());
    for line in acf.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !lower.starts_with(&needle) {
            continue;
        }
        let rest = trimmed[needle.len()..].trim_start();
        if let Some(after_open) = rest.strip_prefix('"') {
            if let Some(end_quote) = after_open.find('"') {
                return Some(after_open[..end_quote].trim().to_string());
            }
        }
    }
    None
}

pub fn steam_title_for_path(full_path: &str) -> Option<String> {
    let normalized = full_path.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    let marker = "/steamapps/common/";
    let idx = lower.find(marker)?;
    let steamapps_dir = Path::new(&normalized[..idx]).join("steamapps");
    let after_common = &normalized[idx + marker.len()..];
    let install_dir = after_common
        .split('/')
        .find(|s| !s.is_empty())?;

    let entries = std::fs::read_dir(&steamapps_dir).ok()?;
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let fname_str = fname.to_string_lossy();
        let fname_lower = fname_str.to_ascii_lowercase();
        if !(fname_lower.starts_with("appmanifest_") && fname_lower.ends_with(".acf")) {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Some(acf_install) = extract_acf_field(&contents, "installdir") else {
            continue;
        };
        if acf_install.eq_ignore_ascii_case(install_dir) {
            if let Some(name) = extract_acf_field(&contents, "name") {
                if !name.is_empty() {
                    return Some(name);
                }
            }
        }
    }
    None
}

fn read_pe_version_string(full_path: &str, field: &str) -> Option<String> {
    if full_path.is_empty() || !Path::new(full_path).is_file() {
        return None;
    }
    let path_w: Vec<u16> = full_path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut handle = 0u32;
        let size = GetFileVersionInfoSizeW(PCWSTR(path_w.as_ptr()), Some(&mut handle));
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(PCWSTR(path_w.as_ptr()), 0, size, buf.as_mut_ptr() as *mut _)
            .is_err()
        {
            return None;
        }

        #[repr(C)]
        #[derive(Copy, Clone)]
        struct LangCp {
            lang: u16,
            cp: u16,
        }

        let tr_key: Vec<u16> = "\\VarFileInfo\\Translation\0".encode_utf16().collect();
        let mut xlate_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut xlate_bytes = 0u32;
        if !VerQueryValueW(
            buf.as_ptr() as *const _,
            PCWSTR(tr_key.as_ptr()),
            &mut xlate_ptr,
            &mut xlate_bytes,
        )
        .as_bool()
            || xlate_ptr.is_null()
            || (xlate_bytes as usize) < std::mem::size_of::<LangCp>()
        {
            return None;
        }

        let count = (xlate_bytes as usize) / std::mem::size_of::<LangCp>();
        let entries = std::slice::from_raw_parts(xlate_ptr as *const LangCp, count);
        for entry in entries {
            let sub = format!("\\StringFileInfo\\{:04x}{:04x}\\{field}", entry.lang, entry.cp);
            let sub_w: Vec<u16> = sub.encode_utf16().chain(std::iter::once(0)).collect();
            let mut val_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            let mut val_len = 0u32;
            if VerQueryValueW(
                buf.as_ptr() as *const _,
                PCWSTR(sub_w.as_ptr()),
                &mut val_ptr,
                &mut val_len,
            )
            .as_bool()
                && !val_ptr.is_null()
                && val_len > 1
            {
                let slice =
                    std::slice::from_raw_parts(val_ptr as *const u16, (val_len - 1) as usize);
                let text = String::from_utf16_lossy(slice)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        None
    }
}

#[derive(Clone)]
struct CachedTitleMeta {
    steam_name: Option<String>,
    product_name: Option<String>,
    file_desc: Option<String>,
    from_exe: String,
}

fn cached_title_meta(pid: u32, exe_name: &str, full_path: Option<&str>) -> CachedTitleMeta {
    static CACHE: OnceLock<Mutex<HashMap<(u32, String), CachedTitleMeta>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let path_key = full_path.unwrap_or("").to_string();
    let key = (pid, path_key);

    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.get(&key) {
            return hit.clone();
        }
    }

    let meta = CachedTitleMeta {
        steam_name: full_path.and_then(steam_title_for_path),
        product_name: full_path.and_then(|p| read_pe_version_string(p, "ProductName")),
        file_desc: full_path.and_then(|p| read_pe_version_string(p, "FileDescription")),
        from_exe: prettify_game_name(exe_name, full_path),
    };

    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 64 {
            guard.clear();
        }
        guard.insert(key, meta.clone());
    }
    meta
}

pub fn resolve_game_name(
    pid: u32,
    exe_name: &str,
    full_path: Option<&str>,
    window_title: &str,
) -> String {
    if is_usable_window_title(window_title, exe_name) {
        return window_title.trim().to_string();
    }

    let meta = cached_title_meta(pid, exe_name, full_path);
    for cand in [meta.steam_name, meta.product_name, meta.file_desc]
        .into_iter()
        .flatten()
    {
        if is_plausible_metadata_title(&cand, exe_name) {
            return cand;
        }
    }
    meta.from_exe
}

pub fn clean_game_name(exe_name: &str, window_title: &str) -> String {
    if is_usable_window_title(window_title, exe_name) {
        return window_title.trim().to_string();
    }
    let trimmed = window_title.trim();
    if !trimmed.is_empty() && trimmed.len() <= 64 && !has_build_or_telemetry_junk(trimmed) {
        return trimmed.to_string();
    }
    Path::new(exe_name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Desktop".into())
}

pub fn is_non_game_exe(exe_name: &str) -> bool {
    NON_GAME_EXES
        .iter()
        .any(|ng| ng.eq_ignore_ascii_case(exe_name))
}

/// Name given to a window whose program file could not be read (protected or elevated
/// process). Many unrelated programs share it, so it is never put on a list.
pub const UNKNOWN_EXE_NAME: &str = "unknown.exe";

fn normalized_exe_entry(entry: &str) -> String {
    let cleaned = entry.trim().trim_matches('"').trim().replace('/', "\\").to_lowercase();
    // `\\?\C:\...` and `\\?\UNC\server\share\...` name the same files as the plain forms.
    let (prefix, rest) = if let Some(rest) = cleaned.strip_prefix(r"\\?\unc\") {
        (r"\\", rest)
    } else if let Some(rest) = cleaned.strip_prefix(r"\\?\") {
        ("", rest)
    } else if let Some(rest) = cleaned.strip_prefix(r"\\") {
        (r"\\", rest)
    } else {
        ("", cleaned.as_str())
    };
    // Doubled separators (a path pasted from a JSON file) mean nothing.
    let mut out = String::from(prefix);
    let mut previous_was_separator = false;
    for ch in rest.chars() {
        if ch == '\\' && previous_was_separator {
            continue;
        }
        previous_was_separator = ch == '\\';
        out.push(ch);
    }
    out
}

/// `1.0.9035`, `120.0.6099.130`: digits in two or more dot-separated groups.
fn is_version_text(text: &str) -> bool {
    let mut groups = 0;
    for group in text.split('.') {
        if group.is_empty() || !group.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        groups += 1;
    }
    groups >= 2
}

/// A normalized path with the folder names that change on every update made equal. Apps
/// that update themselves live in a versioned folder: `...\Discord\app-1.0.9035\`, a bare
/// `...\120.0.6099.130\`, or a Store package `...\WindowsApps\Name_1.2.3.0_x64__publisher\`.
/// A path entry has to keep matching the program after such an update.
fn update_stable_path(normalized: &str) -> String {
    normalized
        .split('\\')
        .map(|part| {
            if is_version_text(part) {
                return "*".to_string();
            }
            if part.strip_prefix("app-").is_some_and(is_version_text) {
                return "app-*".to_string();
            }
            // Store package folder: Name_Version_Architecture_ResourceId_PublisherId.
            let fields: Vec<&str> = part.split('_').collect();
            if fields.len() == 5 && is_version_text(fields[1]) {
                return format!("{}_*_{}", fields[0], fields[4]);
            }
            part.to_string()
        })
        .collect::<Vec<_>>()
        .join("\\")
}

/// Whether one entry of the ignore / "always treat as a game" lists names this program.
///
/// An entry with a folder in it (`D:\Games\Foo\launcher.exe`) is a full path and matches
/// that one program only (also after it updated into a new versioned folder). A bare file
/// name (`launcher.exe`, what older versions stored and what a user may type) matches
/// every program with that name.
pub fn exe_entry_matches(entry: &str, exe_name: &str, full_path: Option<&str>) -> bool {
    let entry = normalized_exe_entry(entry);
    if entry.is_empty() {
        return false;
    }
    if entry.contains('\\') {
        full_path.is_some_and(|path| {
            let path = normalized_exe_entry(path);
            path == entry || update_stable_path(&path) == update_stable_path(&entry)
        })
    } else {
        entry == exe_name.trim().to_lowercase()
    }
}

pub fn is_user_ignored_exe(exe_name: &str, full_path: Option<&str>, ignored_exes: &[String]) -> bool {
    ignored_exes
        .iter()
        .any(|ig| exe_entry_matches(ig, exe_name, full_path))
}

/// `true` when the program is on the user's "always treat as a game" list.
pub fn is_user_forced_exe(exe_name: &str, full_path: Option<&str>, forced_exes: &[String]) -> bool {
    forced_exes
        .iter()
        .any(|f| exe_entry_matches(f, exe_name, full_path))
}

/// Puts a program on the ignore list and takes it off the "always treat as a game" list.
/// It is stored by full path when that is known, so ignoring one `launcher.exe` leaves
/// every other program with that name alone: a bare-name "always a game" entry is kept in
/// that case (the ignore list wins for this program anyway) and only removed when the
/// ignore is itself by name. Returns whether a list changed.
pub fn add_to_ignore_list(
    ignored: &mut Vec<String>,
    forced: &mut Vec<String>,
    exe_name: &str,
    full_path: Option<&str>,
) -> bool {
    let forced_before = forced.len();
    forced.retain(|entry| {
        let names_only_this_program = normalized_exe_entry(entry).contains('\\');
        !(exe_entry_matches(entry, exe_name, full_path)
            && (names_only_this_program || full_path.is_none()))
    });
    let mut changed = forced.len() != forced_before;
    if !is_user_ignored_exe(exe_name, full_path, ignored) {
        ignored.push(full_path.unwrap_or(exe_name).trim().to_string());
        changed = true;
    }
    changed
}

/// `true` for executables that live inside the Windows installation folder (`%SystemRoot%`,
/// which also contains `SystemApps`).
pub fn is_system_app_path(full_path: &str) -> bool {
    let system_root = std::env::var("SystemRoot")
        .or_else(|_| std::env::var("windir"))
        .unwrap_or_else(|_| "C:\\Windows".to_string());
    is_path_under_dir(full_path, &system_root)
}

/// Case-insensitive "is `full_path` inside `dir`" test on whole path components. The previous
/// check looked for the substring `\\windows\\` anywhere, which rejected real games installed
/// in folders such as `...\\Binaries\\Windows\\Game.exe`.
pub fn is_path_under_dir(full_path: &str, dir: &str) -> bool {
    let path = full_path.replace('/', "\\").to_ascii_lowercase();
    let dir = dir.replace('/', "\\").to_ascii_lowercase();
    let dir = dir.trim_end_matches('\\');
    if dir.is_empty() {
        return false;
    }
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.starts_with('\\'))
}

pub fn is_known_game_path(full_path: &str) -> bool {
    let lower = full_path.replace('/', "\\").to_ascii_lowercase();
    KNOWN_GAME_PATH_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

pub fn is_desktop_ui_framework_name(name: &str) -> bool {
    let base = Path::new(name)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string());
    DESKTOP_UI_FRAMEWORK_NAMES
        .iter()
        .any(|fw| fw.eq_ignore_ascii_case(&base))
}

/// A "no" for a process first seen less than this long ago is checked again after
/// [`UI_FRAMEWORK_RECHECK_NEW`], an older one after [`UI_FRAMEWORK_RECHECK_SETTLED`].
const UI_FRAMEWORK_SETTLED_AFTER: std::time::Duration = std::time::Duration::from_secs(10);
const UI_FRAMEWORK_RECHECK_NEW: std::time::Duration = std::time::Duration::from_secs(1);
const UI_FRAMEWORK_RECHECK_SETTLED: std::time::Duration = std::time::Duration::from_secs(10);
const UI_FRAMEWORK_RECHECK_YES: std::time::Duration = std::time::Duration::from_secs(60);

struct UiFrameworkAnswer {
    is_ui_framework: bool,
    /// When the process was first seen, or last went from "yes" to "no".
    first_seen: std::time::Instant,
    checked: std::time::Instant,
}

/// Remembers per process whether it is a desktop program built on a UI framework.
/// [`has_desktop_ui_framework`] looks for nine files and lists every module the process
/// has loaded. That ran four times a second for the whole of a game session, on the game.
///
/// A remembered answer can be out of date: a program may load its UI libraries after it
/// was looked at. So a window is never made the game on a remembered answer alone: the
/// recorder asks afresh at that moment ([`desktop_ui_framework_now`], through
/// [`GameQualifier::admit_confirmed`]).
#[derive(Default)]
struct UiFrameworkCache {
    answers: HashMap<(u32, String), UiFrameworkAnswer>,
}

impl UiFrameworkCache {
    fn key(pid: u32, full_path: Option<&str>) -> (u32, String) {
        (pid, full_path.unwrap_or("").to_ascii_lowercase())
    }

    /// `check` is [`has_desktop_ui_framework`] outside tests.
    fn lookup(
        &mut self,
        pid: u32,
        full_path: Option<&str>,
        now: std::time::Instant,
        check: impl FnOnce() -> bool,
    ) -> bool {
        if let Some(known) = self.answers.get(&Self::key(pid, full_path)) {
            let recheck_after = if known.is_ui_framework {
                UI_FRAMEWORK_RECHECK_YES
            } else if now.saturating_duration_since(known.first_seen) < UI_FRAMEWORK_SETTLED_AFTER
            {
                UI_FRAMEWORK_RECHECK_NEW
            } else {
                UI_FRAMEWORK_RECHECK_SETTLED
            };
            if now.saturating_duration_since(known.checked) < recheck_after {
                return known.is_ui_framework;
            }
        }
        let is_ui_framework = check();
        self.remember(pid, full_path, now, is_ui_framework);
        is_ui_framework
    }

    /// Stores an answer that was just obtained.
    fn remember(
        &mut self,
        pid: u32,
        full_path: Option<&str>,
        now: std::time::Instant,
        is_ui_framework: bool,
    ) {
        let key = Self::key(pid, full_path);
        let first_seen = match self.answers.get(&key) {
            // "Yes" that turns into "no" is most likely a look that failed (the module
            // list cannot be read while the process loads a module): look again as soon
            // as for a new process, not ten seconds later.
            Some(known) if known.is_ui_framework && !is_ui_framework => now,
            Some(known) => known.first_seen,
            None => now,
        };
        if self.answers.len() >= 64 && !self.answers.contains_key(&key) {
            self.answers.clear();
        }
        self.answers.insert(
            key,
            UiFrameworkAnswer {
                is_ui_framework,
                first_seen,
                checked: now,
            },
        );
    }
}

fn ui_framework_cache() -> &'static Mutex<UiFrameworkCache> {
    static CACHE: OnceLock<Mutex<UiFrameworkCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(UiFrameworkCache::default()))
}

fn cached_desktop_ui_framework(pid: u32, full_path: Option<&str>) -> bool {
    match ui_framework_cache().lock() {
        Ok(mut cache) => cache.lookup(pid, full_path, std::time::Instant::now(), || {
            has_desktop_ui_framework(pid, full_path)
        }),
        Err(_) => has_desktop_ui_framework(pid, full_path),
    }
}

/// [`has_desktop_ui_framework`], asked now and not answered from memory. For the moment a
/// window is about to become the game.
pub fn desktop_ui_framework_now(pid: u32, full_path: Option<&str>) -> bool {
    let is_ui_framework = has_desktop_ui_framework(pid, full_path);
    if let Ok(mut cache) = ui_framework_cache().lock() {
        cache.remember(pid, full_path, std::time::Instant::now(), is_ui_framework);
    }
    is_ui_framework
}

pub fn has_desktop_ui_framework(pid: u32, full_path: Option<&str>) -> bool {
    if let Some(path) = full_path {
        if let Some(dir) = Path::new(path).parent() {
            for marker in [
                "Qt5Core.dll",
                "Qt6Core.dll",
                "Qt6Widgets.dll",
                "libcef.dll",
                "WebView2Loader.dll",
                "electron.exe",
                "v8_context_snapshot.bin",
            ] {
                if dir.join(marker).exists() {
                    return true;
                }
            }
            if dir.join("resources").join("app.asar").exists()
                || dir.join("resources").join("electron.asar").exists()
            {
                return true;
            }
        }
    }

    if pid == 0 {
        return false;
    }

    unsafe {
        // Listing the modules fails with ERROR_BAD_LENGTH while the process loads or
        // unloads one; Windows documents "try again" for it. Without that, a busy desktop
        // program looked like "no UI framework" for that poll.
        let mut snap = None;
        for _ in 0..4 {
            match CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) {
                Ok(handle) => {
                    snap = Some(handle);
                    break;
                }
                Err(e) if e.code() == ERROR_BAD_LENGTH.to_hresult() => continue,
                Err(_) => break,
            }
        }
        let Some(snap) = snap else {
            return false;
        };
        let mut entry = MODULEENTRY32W {
            dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = false;
        if Module32FirstW(snap, &mut entry).is_ok() {
            loop {
                let end = entry
                    .szModule
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szModule.len());
                let mod_name = String::from_utf16_lossy(&entry.szModule[..end]);
                if is_desktop_ui_framework_name(&mod_name) {
                    found = true;
                    break;
                }
                if Module32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}

pub fn is_fullscreen_or_borderless_coverage(win_rect: RECT, mon_rect: RECT, style: u32) -> bool {
    let mon_w = (mon_rect.right - mon_rect.left).max(0) as i64;
    let mon_h = (mon_rect.bottom - mon_rect.top).max(0) as i64;
    let mon_area = mon_w.saturating_mul(mon_h);
    if mon_area <= 0 {
        return false;
    }

    let ix_left = win_rect.left.max(mon_rect.left);
    let ix_top = win_rect.top.max(mon_rect.top);
    let ix_right = win_rect.right.min(mon_rect.right);
    let ix_bottom = win_rect.bottom.min(mon_rect.bottom);
    let ix_w = (ix_right - ix_left).max(0) as i64;
    let ix_h = (ix_bottom - ix_top).max(0) as i64;
    let coverage = (ix_w.saturating_mul(ix_h) as f64) / (mon_area as f64);

    if coverage < 0.95 {
        return false;
    }
    let has_caption = (style & WS_CAPTION.0) == WS_CAPTION.0;
    !has_caption || coverage >= 0.985
}

pub fn is_privacy_blocked_window(
    privacy: &PrivacyGuardConfig,
    exe_name: &str,
    window_title: &str,
) -> bool {
    if !privacy.enabled {
        return false;
    }
    if privacy
        .blocked_executables
        .iter()
        .any(|b| b.eq_ignore_ascii_case(exe_name))
    {
        return true;
    }
    let lower_title = window_title.to_ascii_lowercase();
    privacy.blocked_title_substrings.iter().any(|sub| {
        let sub = sub.trim();
        !sub.is_empty() && lower_title.contains(&sub.to_ascii_lowercase())
    })
}

/// How long a window has to look like a game, poll after poll, before it is treated as one.
pub const GAME_QUALIFY_FOR: std::time::Duration = std::time::Duration::from_secs(2);

/// A new window of the process that was the game this recently is the game at once. Games
/// destroy and recreate their window (display-mode change, splash screen to main window),
/// and the recorder forgets the old window the moment it is gone.
pub const GAME_PROCESS_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// Keeps a window that looks like a game only for a moment (a launcher's splash screen, a
/// program passing through full screen) from being taken for the game: one poll that says
/// "game" used to be enough, and the window then stayed the game until it was closed.
#[derive(Debug, Default)]
pub struct GameQualifier {
    /// The window being watched and when it first looked like a game.
    candidate: Option<(isize, std::time::Instant)>,
    /// The process that was last known to be the game, and when.
    recent_game: Option<(u32, std::time::Instant)>,
}

impl GameQualifier {
    /// Call on every poll during which process `pid` is the game.
    pub fn note_active_game(&mut self, pid: u32, now: std::time::Instant) {
        if pid != 0 {
            self.recent_game = Some((pid, now));
        }
    }

    /// [`Self::admit_confirmed`] with nothing left to ask.
    #[cfg(test)]
    fn admit(
        &mut self,
        window: Option<(isize, u32)>,
        trusted: bool,
        now: std::time::Instant,
    ) -> bool {
        self.admit_confirmed(window, trusted, now, || true)
    }

    /// Call once per poll. `window`: the window that looks like a game in this poll, if
    /// any, as (window handle, process id). `trusted`: no waiting for it (it is the game
    /// already, or the user listed its program as a game). Returns whether that window may
    /// be treated as the game now.
    ///
    /// `still_a_game` is asked once a new window has waited long enough, before it is let
    /// through: the place for a check that is too costly for every poll. If it says no,
    /// the wait starts over.
    pub fn admit_confirmed(
        &mut self,
        window: Option<(isize, u32)>,
        trusted: bool,
        now: std::time::Instant,
        still_a_game: impl FnOnce() -> bool,
    ) -> bool {
        let Some((hwnd, pid)) = window else {
            self.candidate = None; // the wait starts over when it stops looking like one
            return false;
        };
        let same_game = self.recent_game.is_some_and(|(game_pid, seen)| {
            game_pid == pid && now.saturating_duration_since(seen) <= GAME_PROCESS_GRACE
        });
        if trusted || same_game {
            self.candidate = None;
            return true;
        }
        match self.candidate {
            Some((watched, since)) if watched == hwnd => {
                if now.saturating_duration_since(since) < GAME_QUALIFY_FOR {
                    return false;
                }
                if still_a_game() {
                    true
                } else {
                    self.candidate = Some((hwnd, now));
                    false
                }
            }
            _ => {
                self.candidate = Some((hwnd, now));
                false
            }
        }
    }
}

/// Accepts borderless, fullscreen, and windowed games `>= 800x600`.
pub fn is_windowed_game_rect(width: i32, height: i32) -> bool {
    width >= 800 && height >= 600
}

#[allow(clippy::too_many_arguments)]
pub fn classify_likely_game(
    exe_name: &str,
    full_path: Option<&str>,
    window_title: &str,
    width: i32,
    height: i32,
    is_fullscreen_coverage: bool,
    is_ui_framework: bool,
    is_overlay_style: bool,
    is_privacy_blocked: bool,
    ignored_exes: &[String],
    forced_exes: &[String],
) -> bool {
    // Privacy Guard and the user's ignore list always win.
    if is_privacy_blocked || is_user_ignored_exe(exe_name, full_path, ignored_exes) {
        return false;
    }
    // The user's "always treat as a game" list is checked BEFORE every automatic veto
    // (built-in non-game list, system folder, UI-framework and overlay heuristics, missing
    // fullscreen/library-path signal). Those heuristics have false negatives - e.g. games built
    // on Qt/CEF/Electron or running windowed outside a known library - and there was no way
    // to override them. Only the minimum window size still applies, so launcher splash screens
    // of a forced executable are not recorded.
    if is_user_forced_exe(exe_name, full_path, forced_exes) {
        return is_windowed_game_rect(width, height);
    }
    if is_non_game_exe(exe_name) {
        return false;
    }
    if let Some(path) = full_path {
        if is_system_app_path(path) {
            return false;
        }
    } else if exe_name.eq_ignore_ascii_case(UNKNOWN_EXE_NAME) && window_title.trim().is_empty() {
        // Avoid locking onto unnamed protected system overlays when OpenProcess fails
        return false;
    }
    if !is_windowed_game_rect(width, height) {
        return false;
    }
    if is_ui_framework || is_overlay_style {
        return false;
    }
    // Positive game signal: fullscreen/borderless >=95% coverage OR known game install library path
    is_fullscreen_coverage || full_path.is_some_and(is_known_game_path)
}

/// Returns current daemon working set memory usage in MiB.
pub fn current_process_ram_mb() -> f32 {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb).is_ok() {
            pmc.WorkingSetSize as f32 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

unsafe fn query_process_image_path(pid: u32) -> Option<String> {
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_WIN32,
        windows::core::PWSTR(buf.as_mut_ptr()),
        &mut len,
    )
    .is_ok();
    let _ = CloseHandle(handle);
    if !ok || len == 0 {
        return None;
    }
    Some(expand_short_path(String::from_utf16_lossy(&buf[..len as usize])))
}

/// A program started through its 8.3 short path (`C:\PROGRA~1\Foo\GAME~1.EXE`, which some
/// launchers and old shortcuts do) is reported under that short path. The ignore and
/// "always a game" lists hold long paths, so the long form is what gets compared and
/// stored. Paths without a `~` (nearly all) are returned as they are, without a disk access.
fn expand_short_path(path: String) -> String {
    if !path.contains('~') {
        return path;
    }
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = [0u16; 1024];
    let len = unsafe { GetLongPathNameW(windows::core::PCWSTR(wide.as_ptr()), Some(&mut buf)) }
        as usize;
    if len == 0 || len > buf.len() {
        return path; // gone, or no access: keep what Windows reported
    }
    String::from_utf16_lossy(&buf[..len])
}

unsafe fn query_window_geometry_and_coverage(hwnd: HWND) -> (i32, i32, bool) {
    let mut wrect = RECT::default();
    if GetWindowRect(hwnd, &mut wrect).is_err() {
        return (0, 0, false);
    }
    let w = (wrect.right - wrect.left).max(0);
    let h = (wrect.bottom - wrect.top).max(0);

    let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let coverage = if !hmon.is_invalid() && GetMonitorInfoW(hmon, &mut mi).as_bool() {
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        is_fullscreen_or_borderless_coverage(wrect, mi.rcMonitor, style)
    } else {
        false
    };
    (w, h, coverage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_framework_check_is_not_repeated_on_every_poll() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        const GAME: &str = r"C:\Games\g.exe";

        // A game (the answer is always "no"), polled four times a second.
        let checks = std::cell::Cell::new(0u32);
        let mut cache = UiFrameworkCache::default();
        let mut poll = |cache: &mut UiFrameworkCache, pid: u32, path: &str, ms: u64| {
            cache.lookup(pid, Some(path), at(ms), || {
                checks.set(checks.get() + 1);
                false
            })
        };
        // Its first ten seconds: looked at once a second.
        for ms in (0..10_000).step_by(250) {
            assert!(!poll(&mut cache, 7, GAME, ms));
        }
        assert_eq!(checks.get(), 10, "40 polls");
        // After that: once every ten seconds.
        for ms in (10_000..130_000).step_by(250) {
            assert!(!poll(&mut cache, 7, GAME, ms));
        }
        assert_eq!(checks.get(), 10 + 12, "480 polls in those two minutes");

        // Another process, or the same id running another program, is looked at afresh;
        // the same program's path written in another case is not.
        let before = checks.get();
        assert!(!poll(&mut cache, 8, GAME, 130_000));
        assert!(!poll(&mut cache, 7, r"C:\Games\other.exe", 130_000));
        assert!(!poll(&mut cache, 7, r"c:\games\G.EXE", 130_000));
        assert_eq!(checks.get() - before, 2);
    }

    #[test]
    fn a_remembered_desktop_framework_answer_is_corrected_within_a_second_while_new() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let checks = std::cell::Cell::new(0u32);
        let answer = std::cell::Cell::new(false);
        let mut cache = UiFrameworkCache::default();
        let mut poll = |ms: u64| {
            cache.lookup(7, Some("app.exe"), at(ms), || {
                checks.set(checks.get() + 1);
                answer.get()
            })
        };

        // A program that loads its UI libraries a moment after its window is up.
        assert!(!poll(0));
        answer.set(true);
        assert!(!poll(250), "remembered");
        assert!(!poll(750), "remembered");
        assert!(poll(1000), "looked at again after a second");
        assert_eq!(checks.get(), 2);

        // "Yes" is kept for a minute.
        answer.set(false); // one look that fails
        assert!(poll(60_750));
        assert_eq!(checks.get(), 2);
        assert!(!poll(61_000));
        answer.set(true);
        // The "no" that replaced a "yes" is not trusted for ten seconds, although the
        // program has been known for a minute: it is looked at again after one.
        assert!(!poll(61_750));
        assert!(poll(62_000));
        assert_eq!(checks.get(), 4);
    }

    #[test]
    fn a_fresh_desktop_framework_answer_replaces_the_remembered_one() {
        let now = std::time::Instant::now();
        let mut cache = UiFrameworkCache::default();
        assert!(!cache.lookup(7, Some("app.exe"), now, || false));
        // What `desktop_ui_framework_now` does with its answer.
        cache.remember(7, Some("APP.EXE"), now, true);
        assert!(cache.lookup(7, Some("app.exe"), now, || panic!("asked again")));
        assert_eq!(cache.answers.len(), 1);
    }

    #[test]
    fn a_window_is_asked_about_once_more_before_it_becomes_the_game() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let asked = std::cell::Cell::new(0u32);
        let mut gate = GameQualifier::default();
        let mut poll = |gate: &mut GameQualifier, ms: u64, trusted: bool, still_a_game: bool| {
            gate.admit_confirmed(Some((7, 42)), trusted, at(ms), || {
                asked.set(asked.get() + 1);
                still_a_game
            })
        };

        // Not asked while the window is still waiting.
        assert!(!poll(&mut gate, 0, false, false));
        assert!(!poll(&mut gate, 1750, false, false));
        assert_eq!(asked.get(), 0);
        // Its two seconds are over, but it turns out not to be a game: the wait starts over.
        assert!(!poll(&mut gate, 2000, false, false));
        assert_eq!(asked.get(), 1);
        assert!(!poll(&mut gate, 2250, false, true));
        assert!(!poll(&mut gate, 3750, false, true));
        assert_eq!(asked.get(), 1);
        // Two seconds later it is asked again, and let through.
        assert!(poll(&mut gate, 4000, false, true));
        assert_eq!(asked.get(), 2);

        // The current game, and a new window of the process that just was the game, are
        // let through without asking.
        assert!(poll(&mut gate, 4250, true, false));
        gate.note_active_game(42, at(4250));
        assert!(poll(&mut gate, 4500, false, false));
        assert_eq!(asked.get(), 2);
    }

    #[test]
    fn the_desktop_framework_cache_does_not_grow_without_limit() {
        let now = std::time::Instant::now();
        let mut cache = UiFrameworkCache::default();
        for pid in 0..500u32 {
            cache.lookup(pid, None, now, || pid % 2 == 0);
            assert!(cache.answers.len() <= 64);
        }
        // What was asked last is still known.
        assert!(!cache.lookup(499, None, now, || panic!("asked again")));
    }

    #[test]
    fn a_window_has_to_look_like_a_game_for_two_seconds_without_a_gap() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let w = |hwnd: isize| Some((hwnd, 100 + hwnd as u32)); // each window its own process
        let mut gate = GameQualifier::default();

        // Seen for the first time, and on the polls that follow: not yet.
        assert!(!gate.admit(w(7), false, at(0)));
        assert!(!gate.admit(w(7), false, at(250)));
        assert!(!gate.admit(w(7), false, at(1750)));
        // Two seconds after it was first seen: it is the game.
        assert!(gate.admit(w(7), false, at(2000)));
        // From then on the recorder passes it as trusted.
        assert!(gate.admit(w(7), true, at(2250)));

        // A window that stops looking like a game starts over.
        let mut gate = GameQualifier::default();
        assert!(!gate.admit(w(7), false, at(0)));
        assert!(!gate.admit(w(7), false, at(1500)));
        assert!(!gate.admit(None, false, at(1750)));
        assert!(!gate.admit(w(7), false, at(2000)));
        assert!(!gate.admit(w(7), false, at(3750)));
        assert!(gate.admit(w(7), false, at(4000)));

        // So does a different window taking its place.
        let mut gate = GameQualifier::default();
        assert!(!gate.admit(w(7), false, at(0)));
        assert!(!gate.admit(w(8), false, at(1900)));
        assert!(!gate.admit(w(8), false, at(2100)));
        assert!(gate.admit(w(8), false, at(3900)));

        // A trusted window never waits, and nothing is admitted without a window.
        let mut gate = GameQualifier::default();
        assert!(gate.admit(w(9), true, at(0)));
        assert!(!gate.admit(None, true, at(250)));
        // A splash screen that is gone after a second never becomes the game.
        assert!(!gate.admit(w(5), false, at(500)));
        assert!(!gate.admit(w(5), false, at(1500)));
        assert!(!gate.admit(None, false, at(1750)));
    }

    #[test]
    fn a_new_window_of_the_process_that_was_just_the_game_does_not_wait() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut gate = GameQualifier::default();

        // Process 42 is the game, window 7, noted on every poll.
        gate.note_active_game(42, at(0));
        assert!(gate.admit(Some((7, 42)), true, at(0)));
        gate.note_active_game(42, at(250));
        // The game closes its window. The recorder has forgotten the game by the next
        // poll (nothing is noted, the new window is not "trusted" by it) ...
        assert!(!gate.admit(None, false, at(500)));
        // ... and the window the same process opens three seconds later is the game at once.
        assert!(gate.admit(Some((8, 42)), false, at(3250)));

        // Another program's window in that moment waits like any other.
        assert!(!gate.admit(Some((9, 43)), false, at(3500)));
        // Long after the game was last seen, its process id means nothing any more.
        let mut gate = GameQualifier::default();
        gate.note_active_game(42, at(0));
        assert!(!gate.admit(Some((8, 42)), false, at(10_250)));
        assert!(gate.admit(Some((8, 42)), false, at(12_250)));
        // Process id 0 ("no game") is never remembered.
        let mut gate = GameQualifier::default();
        gate.note_active_game(0, at(0));
        assert!(!gate.admit(Some((8, 0)), false, at(250)));
    }

    #[test]
    fn forced_game_list_overrides_every_automatic_veto_but_not_ignore_or_privacy() {
        let forced = vec!["  MyQtGame.exe ".to_string()];
        let path = Some("E:\\Stuff\\MyQtGame\\myqtgame.exe");

        // Windowed, unknown install folder, UI framework detected, overlay-style window.
        let auto = classify_likely_game(
            "myqtgame.exe", path, "My Qt Game", 1280, 720, false, true, true, false, &[], &[],
        );
        assert!(!auto, "sanity: automatic detection rejects this window");
        assert!(classify_likely_game(
            "myqtgame.exe", path, "My Qt Game", 1280, 720, false, true, true, false, &[], &forced,
        ));

        // Also beats the built-in non-game list and the system-folder veto.
        let forced_builtin = vec![NON_GAME_EXES[0].to_string()];
        assert!(!classify_likely_game(
            NON_GAME_EXES[0], None, "App", 1920, 1080, true, false, false, false, &[], &[],
        ));
        assert!(classify_likely_game(
            NON_GAME_EXES[0], None, "App", 1920, 1080, true, false, false, false, &[], &forced_builtin,
        ));

        // The ignore list and Privacy Guard always win; tiny splash windows are still skipped.
        let ignored = vec!["MYQTGAME.EXE".to_string()];
        assert!(!classify_likely_game(
            "myqtgame.exe", path, "My Qt Game", 1280, 720, true, false, false, false, &ignored, &forced,
        ));
        assert!(!classify_likely_game(
            "myqtgame.exe", path, "My Qt Game", 1280, 720, true, false, false, true, &[], &forced,
        ));
        assert!(!classify_likely_game(
            "myqtgame.exe", path, "Splash", 640, 360, false, false, false, false, &[], &forced,
        ));

        assert!(is_user_forced_exe("MyQtGame.exe", None, &forced));
        assert!(!is_user_forced_exe("other.exe", None, &forced));
    }

    #[test]
    fn a_path_entry_names_one_program_and_a_bare_name_every_program_called_that() {
        let minecraft = r"C:\Program Files\Java\bin\javaw.exe";
        let other_tool = r"D:\Tools\SomeTool\javaw.exe";

        // Stored by path: only that program.
        let by_path = vec![r"c:/program files/java/BIN/javaw.exe".to_string()];
        assert!(is_user_ignored_exe("javaw.exe", Some(minecraft), &by_path));
        assert!(!is_user_ignored_exe("javaw.exe", Some(other_tool), &by_path));
        // A program whose file cannot be read never matches a path entry.
        assert!(!is_user_ignored_exe("javaw.exe", None, &by_path));

        // A bare name (older config files, or typed by hand): every program with that name.
        let by_name = vec![" JavaW.exe ".to_string()];
        assert!(is_user_ignored_exe("javaw.exe", Some(minecraft), &by_name));
        assert!(is_user_ignored_exe("javaw.exe", Some(other_tool), &by_name));
        assert!(is_user_ignored_exe("javaw.exe", None, &by_name));

        // Quotes from "Copy as path" are accepted; empty entries match nothing.
        let quoted = vec![format!("\"{other_tool}\""), "  ".to_string()];
        assert!(is_user_forced_exe("javaw.exe", Some(other_tool), &quoted));
        assert!(!is_user_forced_exe("", None, &quoted));

        // Other spellings of the same file.
        for spelling in [
            r"\\?\C:\Program Files\Java\bin\javaw.exe",
            r"C:\\Program Files\\Java\\bin\\javaw.exe",
            r#""C:\Program Files\Java\bin\javaw.exe""#,
        ] {
            assert!(
                is_user_ignored_exe("javaw.exe", Some(minecraft), &[spelling.to_string()]),
                "{spelling}"
            );
        }
        let share = r"\\nas\games\Foo\foo.exe";
        assert!(exe_entry_matches(r"\\?\UNC\nas\games\Foo\foo.exe", "foo.exe", Some(share)));
        assert!(!exe_entry_matches(r"\\nas\other\Foo\foo.exe", "foo.exe", Some(share)));

        // The whole decision: ignoring one javaw.exe leaves the other one detectable.
        let detect = |path: &str, ignored: &[String]| {
            classify_likely_game("javaw.exe", Some(path), "Game", 1920, 1080, true, false, false, false, ignored, &[])
        };
        assert!(detect(other_tool, &[]), "sanity: detected without an ignore list");
        assert!(!detect(minecraft, &by_path));
        assert!(detect(other_tool, &by_path));
    }

    #[test]
    fn a_short_8_3_path_is_expanded_to_the_long_one() {
        use windows::Win32::Storage::FileSystem::GetShortPathNameW;

        // No `~`: returned untouched, existing or not.
        assert_eq!(expand_short_path(r"C:\Nope\game.exe".into()), r"C:\Nope\game.exe");
        // A `~` that is not a short name, and a path that does not exist.
        assert_eq!(expand_short_path(r"Q:\no~such\thing.exe".into()), r"Q:\no~such\thing.exe");

        let dir = std::env::temp_dir().join(format!("lumaclip long folder name {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("A Game With A Long Name.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        let long = exe.to_string_lossy().into_owned();
        let wide: Vec<u16> = long.encode_utf16().chain(std::iter::once(0)).collect();
        let mut buf = [0u16; 1024];
        let len = unsafe {
            GetShortPathNameW(windows::core::PCWSTR(wide.as_ptr()), Some(&mut buf))
        } as usize;
        let short = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
        // Short names can be switched off per volume; then there is nothing to expand.
        if short.contains('~') {
            let expanded = expand_short_path(short.clone());
            assert!(
                expanded.to_lowercase().ends_with(r"\a game with a long name.exe"),
                "{short} -> {expanded}"
            );
            // And the list entry for the long path matches the program started that way.
            assert!(exe_entry_matches(&expanded, "A Game With A Long Name.exe", Some(&expand_short_path(short))));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_path_entry_still_matches_after_the_app_updated_itself() {
        let one = |entry: &str, now: &str| exe_entry_matches(entry, "app.exe", Some(now));
        // Squirrel (Discord, Slack, ...): a new app-<version> folder per update.
        assert!(one(
            r"C:\Users\me\AppData\Local\Discord\app-1.0.9035\app.exe",
            r"C:\Users\me\AppData\Local\Discord\app-1.0.9044\app.exe",
        ));
        // Store / MSIX package: the version sits inside the package folder name.
        assert!(one(
            r"C:\Program Files\WindowsApps\Vendor.Player_1.2.3.0_x64__8wekyb3d8bbwe\app.exe",
            r"C:\Program Files\WindowsApps\Vendor.Player_1.2.40.0_x64__8wekyb3d8bbwe\app.exe",
        ));
        // A folder that is nothing but a version number.
        assert!(one(r"D:\Tools\Thing\120.0.1\app.exe", r"D:\Tools\Thing\121.0.0\app.exe"));

        // Still one program only: another app, another publisher, another folder.
        assert!(!one(
            r"C:\Users\me\AppData\Local\Discord\app-1.0.9035\app.exe",
            r"C:\Users\me\AppData\Local\Slack\app-1.0.9035\app.exe",
        ));
        assert!(!one(
            r"C:\Program Files\WindowsApps\Vendor.Player_1.2.3.0_x64__8wekyb3d8bbwe\app.exe",
            r"C:\Program Files\WindowsApps\Vendor.Player_1.2.3.0_x64__otherpublisher\app.exe",
        ));
        assert!(!one(r"D:\Games\Foo2\app.exe", r"D:\Games\Foo3\app.exe"));
        assert!(!one(r"D:\Games\app-store\app.exe", r"D:\Games\app-other\app.exe"));
    }

    #[test]
    fn ignoring_an_app_stores_its_path_and_clears_it_from_the_forced_list() {
        let path = r"D:\Games\Foo\launcher.exe";
        let mut ignored = vec!["notes.exe".to_string()];
        let mut forced = vec![
            "Launcher.exe".to_string(),
            r"E:\Other\launcher.exe".to_string(),
            r"d:/games/foo/LAUNCHER.exe".to_string(),
        ];

        assert!(add_to_ignore_list(&mut ignored, &mut forced, "launcher.exe", Some(path)));
        assert_eq!(ignored, vec!["notes.exe".to_string(), path.to_string()]);
        // Only the forced entry for this very program goes. "Every Launcher.exe is a game"
        // still holds for the other launchers (the ignore list wins for this one), and
        // another program's path entry is untouched.
        assert_eq!(forced, vec!["Launcher.exe".to_string(), r"E:\Other\launcher.exe".to_string()]);
        assert!(!classify_likely_game(
            "launcher.exe", Some(path), "Foo", 1920, 1080, true, false, false, false, &ignored, &forced,
        ));

        // Ignored by name (path unknown): the bare-name force contradicts it and is removed.
        let mut forced_by_name = vec!["Tool.EXE".to_string()];
        let mut ignored_by_name = Vec::new();
        assert!(add_to_ignore_list(&mut ignored_by_name, &mut forced_by_name, "tool.exe", None));
        assert!(forced_by_name.is_empty());

        // Again: nothing to do.
        assert!(!add_to_ignore_list(&mut ignored, &mut forced, "launcher.exe", Some(path)));
        assert_eq!(ignored.len(), 2);

        // Path unknown: falls back to the name. Already covered by a name entry: no duplicate.
        assert!(add_to_ignore_list(&mut ignored, &mut forced, "tool.exe", None));
        assert_eq!(ignored.last().map(String::as_str), Some("tool.exe"));
        assert!(!add_to_ignore_list(&mut ignored, &mut forced, "NOTES.EXE", Some(r"C:\x\notes.exe")));
    }

    /// Regression: `\\windows\\` was matched anywhere in the path, so games shipped in a folder
    /// named `Windows` were classified as system apps and never recorded.
    #[test]
    fn more_launcher_folders_count_and_the_unreal_editor_does_not() {
        assert!(is_known_game_path(r"D:\Rockstar Games\Grand Theft Auto V\GTA5.exe"));
        assert!(is_known_game_path(r"C:\Amazon Games\Library\New World\Bin64\NewWorld.exe"));
        assert!(is_known_game_path(r"C:\Program Files\HoYoPlay\games\Genshin Impact game\GenshinImpact.exe"));
        // Installed under "\Epic Games\", which the markers match, but it is an editor.
        assert!(is_non_game_exe("UnrealEditor.exe"));
    }

    #[test]
    fn system_app_check_is_a_prefix_test_against_the_windows_folder() {
        let root = "C:\\Windows";
        assert!(is_path_under_dir("C:\\Windows\\System32\\notepad.exe", root));
        assert!(is_path_under_dir("c:/windows/SystemApps/Shell/host.exe", root));
        assert!(is_path_under_dir("C:\\WINDOWS\\explorer.exe", "C:\\Windows\\"));

        for game in [
            "D:\\SteamLibrary\\steamapps\\common\\Game\\Binaries\\Windows\\Game.exe",
            "E:\\Games\\Windows\\Game.exe",
            "C:\\WindowsGames\\Game.exe",
            "C:\\Windows.old\\Game.exe",
        ] {
            assert!(!is_path_under_dir(game, root), "{game} is not a system app");
        }
        assert!(!is_path_under_dir("C:\\Windows", root), "the folder itself is not inside it");
        assert!(!is_path_under_dir("C:\\Windows\\x.exe", ""));

        // And the real check on this machine.
        let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        assert!(is_system_app_path(&format!("{sysroot}\\System32\\cmd.exe")));
        assert!(!is_system_app_path(
            "D:\\SteamLibrary\\steamapps\\common\\Game\\Binaries\\Windows\\Game.exe"
        ));
    }

    #[test]
    fn clean_game_name_prefers_short_title_and_falls_back_to_exe_stem() {
        assert_eq!(
            clean_game_name("eldenring.exe", "  ELDEN RING™  "),
            "ELDEN RING™"
        );
        assert_eq!(clean_game_name("valorant.exe", ""), "valorant");
        let long_title = "A".repeat(80);
        assert_eq!(clean_game_name("Cyberpunk2077.exe", &long_title), "Cyberpunk2077");
        assert_eq!(clean_game_name("", ""), "Desktop");
    }

    #[test]
    fn privacy_guard_blocks_matching_exes_and_titles_case_insensitively() {
        let mut privacy = PrivacyGuardConfig::default();
        assert!(is_privacy_blocked_window(
            &privacy,
            "1password.exe",
            "Vault"
        ));
        assert!(is_privacy_blocked_window(
            &privacy,
            "chrome.exe",
            "New Tab - InPrivate"
        ));
        assert!(is_privacy_blocked_window(
            &privacy,
            "firefox.exe",
            "My Bitwarden Vault"
        ));
        assert!(!is_privacy_blocked_window(
            &privacy,
            "eldenring.exe",
            "ELDEN RING"
        ));

        privacy.enabled = false;
        assert!(!is_privacy_blocked_window(
            &privacy,
            "1password.exe",
            "InPrivate"
        ));
    }

    #[test]
    fn launcher_and_overlay_exes_are_excluded_from_games() {
        for exe in [
            "steam.exe",
            "EpicGamesLauncher.exe",
            "EADesktop.exe",
            "Battle.net.exe",
            "RiotClientServices.exe",
            "RiotClientUx.exe",
            "UbisoftConnect.exe",
            "upc.exe",
            "GalaxyClient.exe",
            "XboxPcApp.exe",
            "obs64.exe",
            "vlc.exe",
            "mpv.exe",
            "NVIDIA Overlay.exe",
            "NVIDIA App.exe",
            "SystemSettings.exe",
            "Teams.exe",
            "Slack.exe",
            "LumaClip.exe",
            "lumaclip-studio.exe",
            "NVIDIA Share.exe",
            "ShareX.exe",
            "HandBrake.exe",
            "ffmpeg.exe",
            "ffplay.exe",
            "Zoom.exe",
            "AppleMusic.exe",
            "PhoneExperienceHost.exe",
            "Widgets.exe",
            "LumaClipSetup.exe",
            "LumaClipUninstaller.exe",
            "conhost.exe",
            "OpenConsole.exe",
            "wt.exe",
            "Cursor.exe",
            "Windsurf.exe",
            "rider64.exe",
            "clion64.exe",
            "idea64.exe",
            "pycharm64.exe",
            "sublimetext.exe",
            "wezterm-gui.exe",
            "alacritty.exe",
            "kitty.exe",
            "GoogleDriveFS.exe",
            "OneDrive.exe",
            "Dropbox.exe",
            "Everything.exe",
            "Notion.exe",
            "Obsidian.exe",
            "PowerToys.exe",
            "PowerToys.Settings.exe",
            "lghub.exe",
            "lghub_agent.exe",
            "iCUE.exe",
            "MSIAfterburner.exe",
            "RTSS.exe",
            "HWiNFO64.exe",
            "TranslucentTB.exe",
            "wallpaper32.exe",
            "wallpaper64.exe",
            "WaveLink.exe",
            "StreamDeck.exe",
            "SteelSeriesGG.exe",
            "RazerSynapse.exe",
            "GoXLRApp.exe",
            "VoiceMeeter.exe",
            "Overwolf.exe",
        ] {
            assert!(is_non_game_exe(exe), "expected {exe} to be non-game");
            assert!(!classify_likely_game(
                exe,
                Some(&format!("C:\\Program Files\\Vendor\\{exe}")),
                "App",
                2176,
                1410,
                true,
                false,
                false,
                false,
                &[],
                &[],
            ));
        }
    }

    #[test]
    fn positive_game_signals_exclude_windowed_utilities_and_ui_frameworks() {
        // Windowed peripheral/desktop utility (2176x1410 on 4K) is rejected even if not on denylist
        assert!(!classify_likely_game(
            "SomeUtility.exe",
            Some("C:\\Program Files\\Vendor\\SomeUtility.exe"),
            "Mixer Window",
            2176,
            1410,
            false,
            false,
            false,
            false,
            &[],
            &[],
        ));

        // UI framework (Qt6/Electron/CEF/WebView2/WPF) is rejected even if fullscreen
        assert!(!classify_likely_game(
            "QtApp.exe",
            Some("C:\\Program Files\\Vendor\\QtApp.exe"),
            "Qt6 App",
            3840,
            2160,
            true,
            true,
            false,
            false,
            &[],
            &[],
        ));
        assert!(is_desktop_ui_framework_name("Qt6Core.dll"));
        assert!(is_desktop_ui_framework_name("C:\\app\\WebView2Loader.dll"));
        assert!(is_desktop_ui_framework_name("libcef.dll"));

        // Overlay window styles rejected cleanly (and Privacy Guard still runs independently)
        assert!(is_overlay_window_style(WS_EX_LAYERED.0, false));
        assert!(!is_overlay_window_style(WS_EX_LAYERED.0, true));
        assert!(is_overlay_window_style(WS_EX_NOACTIVATE.0, true));
        assert!(is_overlay_window_style(WS_EX_TRANSPARENT.0, true));
        assert!(is_overlay_window_style(WS_EX_TOOLWINDOW.0, true));
        assert!(!classify_likely_game(
            "OverlayHud.exe",
            Some("C:\\Program Files\\Vendor\\OverlayHud.exe"),
            "HUD",
            3840,
            2160,
            true,
            false,
            true,
            false,
            &[],
            &[],
        ));
        // Layered privacy-blocked app still reports is_privacy_blocked_window = true
        assert!(is_privacy_blocked_window(
            &PrivacyGuardConfig::default(),
            "1password.exe",
            "1Password Vault"
        ));

        // User-ignored exe is rejected even if fullscreen in a Steam library folder
        assert!(!classify_likely_game(
            "wallpaper_app.exe",
            Some("D:\\SteamLibrary\\steamapps\\common\\App\\wallpaper_app.exe"),
            "Wallpaper",
            3840,
            2160,
            true,
            false,
            false,
            false,
            &["Wallpaper_App.exe".into()],
            &[],
        ));

        // Known game install paths are accepted even when windowed (>= 800x600)
        for path in [
            "D:\\SteamLibrary\\steamapps\\common\\EldenRing\\eldenring.exe",
            "C:\\Program Files\\Epic Games\\Fortnite\\FortniteGame.exe",
            "C:\\XboxGames\\Halo Infinite\\Content\\HaloInfinite.exe",
            "C:\\Riot Games\\VALORANT\\live\\VALORANT.exe",
            "D:\\GOG Games\\Cyberpunk 2077\\Cyberpunk2077.exe",
            "D:\\EA Games\\Apex\\r5apex.exe",
            "C:\\Ubisoft\\Ubisoft Game Launcher\\games\\Siege\\RainbowSix.exe",
            "C:\\Program Files (x86)\\Battle.net\\Overwatch\\Overwatch.exe",
        ] {
            assert!(is_known_game_path(path), "expected known game path: {path}");
            assert!(classify_likely_game(
                "game.exe",
                Some(path),
                "My Game",
                1280,
                720,
                false,
                false,
                false,
                false,
                &[],
                &[],
            ));
        }

        // Tiny dialogs < 800x600 rejected even in Steam folder
        assert!(!classify_likely_game(
            "game.exe",
            Some("D:\\SteamLibrary\\steamapps\\common\\MyGame\\game.exe"),
            "Splash",
            640,
            480,
            false,
            false,
            false,
            false,
            &[],
            &[],
        ));

        // Windows\ and SystemApps\ processes rejected even if fullscreen
        assert!(!classify_likely_game(
            "SomeUtility.exe",
            Some("C:\\Windows\\SystemApps\\Microsoft.Windows.App\\SomeUtility.exe"),
            "Settings",
            3840,
            2160,
            true,
            false,
            false,
            false,
            &[],
            &[],
        ));

        // Fullscreen / borderless >=95% coverage helper checks
        let mon = RECT { left: 0, top: 0, right: 3840, bottom: 2160 };
        // Borderless fullscreen (no WS_CAPTION)
        assert!(is_fullscreen_or_borderless_coverage(
            RECT { left: 0, top: 0, right: 3840, bottom: 2160 },
            mon,
            0
        ));
        // Windowed Wave Link (2176x1410) with caption -> ~37% coverage -> false
        assert!(!is_fullscreen_or_borderless_coverage(
            RECT { left: 200, top: 200, right: 2376, bottom: 1610 },
            mon,
            WS_CAPTION.0
        ));
        // Normal maximized desktop window with title bar & taskbar (~96% height) -> false
        assert!(!is_fullscreen_or_borderless_coverage(
            RECT { left: 0, top: 0, right: 3840, bottom: 2100 },
            mon,
            WS_CAPTION.0
        ));

        // Elevated/protected fullscreen game where OpenProcess fails still works via fullscreen coverage
        assert!(classify_likely_game(
            "unknown.exe",
            None,
            "VALORANT  ",
            3840,
            2160,
            true,
            false,
            false,
            false,
            &[],
            &[],
        ));
        // Unnamed protected overlay rejected
        assert!(!classify_likely_game(
            "unknown.exe",
            None,
            "",
            3840,
            2160,
            true,
            false,
            false,
            false,
            &[],
            &[],
        ));
    }

    #[test]
    fn resolve_game_name_rejects_telemetry_titles_and_uses_steam_or_prettified_exe() {
        let root = std::env::temp_dir().join(format!(
            "lumaclip_steam_lookup_{}",
            std::process::id()
        ));
        let steamapps = root.join("steamapps");
        let game_bin = steamapps
            .join("common")
            .join("CodenameLarp")
            .join("Project")
            .join("Binaries")
            .join("Win64");
        std::fs::create_dir_all(&game_bin).unwrap();
        std::fs::write(
            steamapps.join("appmanifest_999999.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"999999\"\n\t\"name\"\t\"ARC Raiders Playtest\"\n\t\"installdir\"\t\"CodenameLarp\"\n}\n",
        )
        .unwrap();

        let exe_path = game_bin.join("PioneerGame-Win64-Shipping.exe");
        let exe_str = exe_path.to_string_lossy().into_owned();

        // Dynamic FPS/frame-time title is rejected -> resolves clean Steam title
        assert_eq!(
            resolve_game_name(
                4242,
                "PioneerGame-Win64-Shipping.exe",
                Some(&exe_str),
                "Americas | larp 29 fps 34.8 ms/frame 6591 draws/frame",
            ),
            "ARC Raiders Playtest"
        );

        // Clean existing window titles remain untouched (never splits existing Libraries)
        assert_eq!(
            resolve_game_name(4242, "PathOfExileSteam.exe", Some(&exe_str), "Path of Exile 2"),
            "Path of Exile 2"
        );
        assert_eq!(
            resolve_game_name(4242, "eldenring.exe", Some(&exe_str), "ELDEN RING™"),
            "ELDEN RING™"
        );

        // Prettified exe / Unreal folder fallback when no Steam manifest exists
        assert_eq!(
            prettify_game_name(
                "Client-Win64-Shipping.exe",
                Some(r"D:\Games\WutheringWaves\Binaries\Win64\Client-Win64-Shipping.exe")
            ),
            "Wuthering Waves"
        );
        assert_eq!(
            prettify_game_name("Cyberpunk2077.exe", None),
            "Cyberpunk 2077"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
