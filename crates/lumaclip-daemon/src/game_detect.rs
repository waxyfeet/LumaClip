use lumaclip_core::PrivacyGuardConfig;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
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
    WS_CAPTION, WS_EX_TOOLWINDOW,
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
    "premiere pro.exe",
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
    pub window_title: String,
    pub is_likely_game: bool,
    pub is_privacy_blocked: bool,
}

/// Inspects the current foreground window and, if the foreground is LumaClip itself or a
/// non-game application, falls back to top-to-bottom `EnumWindows` Z-order scanning so
/// launching LumaClip mid-game immediately detects already-running games.
pub fn find_active_game_window(
    privacy: &PrivacyGuardConfig,
    ignored_exes: &[String],
) -> Option<ForegroundWindowInfo> {
    let fg = inspect_foreground_window(privacy, ignored_exes);
    if let Some(ref info) = fg {
        if info.is_privacy_blocked || info.is_likely_game {
            return fg;
        }
    }

    if let Some(z_game) = find_top_z_order_game_window(privacy, ignored_exes) {
        return Some(z_game);
    }

    fg
}

pub fn inspect_foreground_window(
    privacy: &PrivacyGuardConfig,
    ignored_exes: &[String],
) -> Option<ForegroundWindowInfo> {
    unsafe {
        let hwnd = GetForegroundWindow();
        inspect_window_hwnd(hwnd, privacy, ignored_exes, false)
    }
}

unsafe fn inspect_window_hwnd(
    hwnd: HWND,
    privacy: &PrivacyGuardConfig,
    ignored_exes: &[String],
    require_title_and_non_toolwindow: bool,
) -> Option<ForegroundWindowInfo> {
    if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return None;
    }

    if require_title_and_non_toolwindow {
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return None;
        }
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
        .unwrap_or_else(|| "unknown.exe".into());

    let (w, h, is_fullscreen_coverage) = query_window_geometry_and_coverage(hwnd);
    let non_game_candidate = is_non_game_exe(&exe_name)
        || is_user_ignored_exe(&exe_name, ignored_exes)
        || full_path.as_deref().is_some_and(is_system_app_path)
        || (!is_fullscreen_coverage && !full_path.as_deref().is_some_and(is_known_game_path));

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
        && has_desktop_ui_framework(pid, full_path.as_deref());

    let is_likely_game = classify_likely_game(
        &exe_name,
        full_path.as_deref(),
        &window_title,
        w,
        h,
        is_fullscreen_coverage,
        is_ui_framework,
        is_privacy_blocked,
        ignored_exes,
    );

    Some(ForegroundWindowInfo {
        hwnd_raw: hwnd.0 as isize,
        pid,
        exe_name,
        window_title,
        is_likely_game,
        is_privacy_blocked,
    })
}

struct EnumGameSearch<'a> {
    privacy: &'a PrivacyGuardConfig,
    ignored_exes: &'a [String],
    found: Option<ForegroundWindowInfo>,
}

unsafe extern "system" fn enum_game_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam.0 as *mut EnumGameSearch<'_>);
    if let Some(info) = inspect_window_hwnd(hwnd, state.privacy, state.ignored_exes, true) {
        if info.is_likely_game && !info.is_privacy_blocked {
            state.found = Some(info);
            return BOOL(0);
        }
    }
    BOOL(1)
}

fn find_top_z_order_game_window(
    privacy: &PrivacyGuardConfig,
    ignored_exes: &[String],
) -> Option<ForegroundWindowInfo> {
    let mut state = EnumGameSearch {
        privacy,
        ignored_exes,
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

pub fn clean_game_name(exe_name: &str, window_title: &str) -> String {
    let trimmed = window_title.trim();
    if !trimmed.is_empty() && trimmed.len() <= 64 {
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

pub fn is_user_ignored_exe(exe_name: &str, ignored_exes: &[String]) -> bool {
    ignored_exes
        .iter()
        .any(|ig| ig.trim().eq_ignore_ascii_case(exe_name))
}

pub fn is_system_app_path(full_path: &str) -> bool {
    let lower = full_path.replace('/', "\\").to_ascii_lowercase();
    lower.contains("\\windows\\") || lower.contains("\\systemapps\\")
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
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid)
        else {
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
    is_privacy_blocked: bool,
    ignored_exes: &[String],
) -> bool {
    if is_privacy_blocked
        || is_non_game_exe(exe_name)
        || is_user_ignored_exe(exe_name, ignored_exes)
    {
        return false;
    }
    if let Some(path) = full_path {
        if is_system_app_path(path) {
            return false;
        }
    } else if exe_name.eq_ignore_ascii_case("unknown.exe") && window_title.trim().is_empty() {
        // Avoid locking onto unnamed protected system overlays when OpenProcess fails
        return false;
    }
    if !is_windowed_game_rect(width, height) {
        return false;
    }
    if is_ui_framework {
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
    Some(String::from_utf16_lossy(&buf[..len as usize]))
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
            &[],
        ));
        assert!(is_desktop_ui_framework_name("Qt6Core.dll"));
        assert!(is_desktop_ui_framework_name("C:\\app\\WebView2Loader.dll"));
        assert!(is_desktop_ui_framework_name("libcef.dll"));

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
            &["Wallpaper_App.exe".into()],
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
            &[],
        ));
    }
}
