mod alone;
mod names;
mod private_windows;

pub use names::{
    is_name_for_every_clip, prettify_game_name, resolve_game_name, steam_title_for_path,
};
pub(crate) use alone::{is_alone, pointer_is_in};
pub use private_windows::{is_privacy_blocked_window, private_name, private_window_in};

use lumaclip_core::PrivacyGuardConfig;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, BOOL, ERROR_BAD_LENGTH, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Storage::FileSystem::GetLongPathNameW;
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
    EnumWindows, GetForegroundWindow, GetShellWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, GWL_EXSTYLE,
    GWL_STYLE, WS_CAPTION, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    WS_MAXIMIZE, WS_THICKFRAME,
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
    "librewolf.exe",
    "waterfox.exe",
    "floorp.exe",
    "palemoon.exe",
    "seamonkey.exe",
    "chromium.exe",
    "thorium.exe",
    "arc.exe",
    "duckduckgo.exe",
    "iexplore.exe",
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
    "uplaywebcore.exe",
    "riot client.exe",
    "leagueclient.exe",
    "leagueclientux.exe",
    "leagueclientuxrender.exe",
    "amazon games.exe",
    "amazon games ui.exe",
    "hyp.exe",
    "crashreportclient.exe",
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
    "thunderbird.exe",
    "outlook.exe",
    "olk.exe",
    "winword.exe",
    "excel.exe",
    "powerpnt.exe",
    "onenote.exe",
    "soffice.bin",
    "acrobat.exe",
    "acrord32.exe",
    "sumatrapdf.exe",
    // Other computers in a window
    "mstsc.exe",
    "msrdc.exe",
    "anydesk.exe",
    "teamviewer.exe",
    "rustdesk.exe",
    "vncviewer.exe",
    "tvnviewer.exe",
    "wfica32.exe",
    "vmware.exe",
    "vmplayer.exe",
    "vmware-view.exe",
    "virtualbox.exe",
    "virtualboxvm.exe",
    "vmconnect.exe",
    // Media / Recording / Overlays / Utilities / IDEs / Terminals / LumaClip
    "spotify.exe",
    "applemusic.exe",
    "vlc.exe",
    "mpv.exe",
    "mpvnet.exe",
    "mpc-hc.exe",
    "mpc-hc64.exe",
    "mpc-be.exe",
    "mpc-be64.exe",
    "potplayer.exe",
    "potplayer64.exe",
    "potplayermini.exe",
    "potplayermini64.exe",
    "kmplayer.exe",
    "kmplayer64.exe",
    "smplayer.exe",
    "wmplayer.exe",
    "microsoft.media.player.exe",
    "kodi.exe",
    "plex.exe",
    "stremio.exe",
    "jellyfinmediaplayer.exe",
    "photos.exe",
    "microsoft.photos.exe",
    "i_view32.exe",
    "i_view64.exe",
    "fsviewer.exe",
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
    "webstorm64.exe",
    "phpstorm64.exe",
    "goland64.exe",
    "rubymine64.exe",
    "datagrip64.exe",
    "studio64.exe",
    "sublimetext.exe",
    "sublime_text.exe",
    // Lives under "\\Epic Games\\UE_5.x\\", which the game-path markers match.
    "unrealeditor.exe",
    "ue4editor.exe",
    "unrealeditorfortnite-win64-shipping.exe",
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

/// Folders in which game libraries put games.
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
    // Battle.net's games: `World of Warcraft\_retail_\`, `...\_classic_era_\`.
    "\\_retail_\\",
    "\\_classic_",
    "\\rockstar games\\",
    "\\amazon games\\",
    "\\hoyoplay\\",
    "\\itch\\apps\\",
    // The Java that the Minecraft launchers bring along for Minecraft alone.
    "\\.minecraft\\runtime\\",
    "\\minecraft launcher\\runtime\\",
    "\\packages\\microsoft.4297127d64ec6_8wekyb3d8bbwe\\localcache\\local\\runtime\\",
];

/// Folders inside those libraries that hold programs which are not games.
const LIBRARY_TOOL_MARKERS: &[&str] = &[
    "\\steamapps\\common\\wallpaper_engine\\",
    "\\steamapps\\common\\steamvr\\",
    "\\steamapps\\common\\lossless scaling\\",
    "\\steamapps\\common\\soundpad\\",
    "\\steamapps\\common\\aseprite\\",
    "\\steamapps\\common\\krita\\",
    "\\steamapps\\common\\godot engine\\",
    "\\steamapps\\common\\rpg maker m",
    "\\epic games\\launcher\\",
    "\\epic games\\ue_",
    "\\riot games\\riot client\\",
    "\\rockstar games\\launcher\\",
    "\\rockstar games\\social club\\",
];

/// Games that are installed outside every library and are often played in a window.
const KNOWN_GAME_EXES: &[&str] = &["robloxplayerbeta.exe", "minecraft.windows.exe"];

/// How the program files of emulators begin. Many are built with Qt, which speaks against
/// a game elsewhere; an emulator that fills the screen is playing one.
const EMULATOR_EXE_STARTS: &[&str] = &[
    "azahar",
    "cemu",
    "citra",
    "citron",
    "dolphin",
    "duckstation",
    "eden",
    "flycast",
    "lime3ds",
    "mame",
    "melonds",
    "mgba",
    "pcsx2",
    "ppsspp",
    "project64",
    "retroarch",
    "rpcs3",
    "ryujinx",
    "scummvm",
    "shadps4",
    "snes9x",
    "vita3k",
    "xemu",
    "xenia",
    "yuzu",
    // For phone games: BlueStacks, LDPlayer.
    "hd-player",
    "dnplayer",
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
    // Firefox and its relatives, Chromium's, WinUI, GTK, Flutter.
    "xul.dll",
    "chrome.dll",
    "chrome_elf.dll",
    "microsoft.ui.xaml.dll",
    "libgtk-3-0.dll",
    "libgtk-4-1.dll",
    "flutter_windows.dll",
];

#[derive(Debug, Clone)]
pub struct ForegroundWindowInfo {
    pub hwnd_raw: isize,
    pub pid: u32,
    pub exe_name: String,
    pub full_path: Option<String>,
    pub window_title: String,
    pub is_likely_game: bool,
    /// More than a guess from the looks of the window: the user listed the program as a
    /// game, or a game library installed it. Such a game should not lose its place to a
    /// window that only fills the screen.
    pub is_known_game: bool,
    pub is_privacy_blocked: bool,
}

/// The user's per-executable overrides for automatic game detection.
#[derive(Debug, Clone, Copy)]
pub struct GameLists<'a> {
    /// `video.ignored_game_executables`: never treat as a game.
    pub ignored: &'a [String],
    /// `video.forced_game_executables`: always treat as a game.
    pub forced: &'a [String],
}

/// Inspects the current foreground window and, if the foreground is LumaClip itself or a
/// non-game application, falls back to the other windows from top to bottom, so launching
/// LumaClip mid-game immediately detects already-running games. Among those, a known game
/// comes before a window that only fills the screen.
///
/// Meant to be asked several times a second. Costs a few microseconds per open window; the
/// program of a window that was not there before is looked up once.
pub fn find_active_game_window(
    privacy: &PrivacyGuardConfig,
    lists: GameLists<'_>,
) -> Option<ForegroundWindowInfo> {
    let in_front = look_at(unsafe { GetForegroundWindow() }, privacy, lists).map(|look| look.info);
    if in_front.as_ref().is_some_and(|w| w.is_privacy_blocked || w.is_likely_game) {
        return in_front;
    }
    let mut fills_the_screen = None;
    for hwnd in open_windows() {
        if ex_style(hwnd) & WS_EX_TOOLWINDOW.0 != 0 {
            continue;
        }
        let Some(Look { info, verdict: Ok(evidence), .. }) = look_at(hwnd, privacy, lists) else {
            continue;
        };
        if info.window_title.trim().is_empty() || is_cloaked(hwnd) {
            continue;
        }
        if evidence == Evidence::Strong {
            return Some(info);
        }
        fills_the_screen.get_or_insert(info);
    }
    fills_the_screen.or(in_front)
}

/// A program that fills the screen and is still not taken for a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassedOver {
    /// "Notepad++"
    pub name: String,
    pub exe_name: String,
    /// What "Always treat as a game" should store when the user knows better.
    pub full_path: Option<String>,
    /// "Notepad++ is maximised, not full screen."
    pub reason: String,
}

/// Why LumaClip goes on waiting although a program fills the screen: about the topmost
/// window that does so, LumaClip's own aside. `None` when there is no such window, or when
/// it is a game.
///
/// For the "Waiting for a game" panel, asked while someone looks at it. Reads the
/// program's name from its file, so not for the thread that captures.
pub fn why_not_a_game(privacy: &PrivacyGuardConfig, lists: GameLists<'_>) -> Option<PassedOver> {
    let desktop = unsafe { GetShellWindow() };
    for hwnd in open_windows() {
        if hwnd == desktop || is_overlay_window_style(ex_style(hwnd), true) || is_cloaked(hwnd) {
            continue;
        }
        let Some(look) = look_at(hwnd, privacy, lists) else {
            continue;
        };
        if look.placement == Placement::InAWindow || look.info.window_title.trim().is_empty() {
            continue;
        }
        let reason = look.verdict.err()?;
        let ForegroundWindowInfo { exe_name, full_path, .. } = look.info;
        let name = names::program_display_name(&exe_name, full_path.as_deref());
        let reason = reason.sentence(&name);
        return Some(PassedOver { name, exe_name, full_path, reason });
    }
    None
}

/// A window, and what was decided about it.
struct Look {
    info: ForegroundWindowInfo,
    placement: Placement,
    verdict: Result<Evidence, NotAGame>,
}

fn look_at(hwnd: HWND, privacy: &PrivacyGuardConfig, lists: GameLists<'_>) -> Option<Look> {
    if hwnd.0.is_null() || !is_open(hwnd) {
        return None;
    }
    let program = program_of(hwnd)?;
    let (exe_name, full_path) = (program.exe_name.as_str(), program.full_path.as_deref());
    let window_title = window_title(hwnd);
    let (width, height, placement) = size_and_placement(hwnd);
    let is_privacy_blocked = is_privacy_blocked_window(privacy, exe_name, &window_title);
    let verdict = classify_likely_game(
        &WindowFacts {
            exe_name,
            full_path,
            title: &window_title,
            width,
            height,
            placement,
            is_overlay: is_overlay_window_style(
                ex_style(hwnd),
                is_from_a_game_library(exe_name, full_path),
            ),
            is_private: is_privacy_blocked,
        },
        lists,
        || cached_desktop_ui_framework(program.pid, full_path),
    );
    Some(Look {
        info: ForegroundWindowInfo {
            hwnd_raw: hwnd.0 as isize,
            pid: program.pid,
            exe_name: program.exe_name.clone(),
            full_path: program.full_path.clone(),
            window_title,
            is_likely_game: verdict.is_ok(),
            is_known_game: verdict == Ok(Evidence::Strong),
            is_privacy_blocked,
        },
        placement,
        verdict,
    })
}

/// Every window that is open and not minimised, the one on top first.
fn open_windows() -> Vec<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, windows: LPARAM) -> BOOL {
        if is_open(hwnd) {
            (*(windows.0 as *mut Vec<HWND>)).push(hwnd);
        }
        BOOL(1)
    }
    let mut windows: Vec<HWND> = Vec::with_capacity(64);
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut windows as *mut Vec<HWND> as isize));
    }
    windows
}

fn is_open(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
}

/// Windows keeps some windows "visible" that nobody can see: a sleeping Store app, a
/// window on another virtual desktop.
fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    let asked = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    asked.is_ok() && cloaked != 0
}

fn ex_style(hwnd: HWND) -> u32 {
    unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 }
}

/// Windows answers this from its own memory for windows of other programs, so a program
/// that hangs does not hold anything up.
pub(crate) fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len.min(buf.len())])
}

#[derive(Debug)]
struct Program {
    pid: u32,
    exe_name: String,
    full_path: Option<String>,
}

/// How soon a program whose path could not be read is asked again: it may only just have
/// been starting. Games with an anti-cheat never answer.
const PROGRAM_RETRY: Duration = Duration::from_secs(5);

struct KnownProgram {
    program: Arc<Program>,
    read: Instant,
    seen: Instant,
}

/// Which program every window belongs to.
///
/// To read a program's path its process has to be opened. For every window on the desktop,
/// four times a second and all day, that adds up. A window with the same handle, thread
/// and process is still the same window, so its program is read once, when it appears.
#[derive(Default)]
struct ProgramCache {
    windows: HashMap<(isize, u32, u32), KnownProgram>,
}

impl ProgramCache {
    fn lookup(
        &mut self,
        window: (isize, u32, u32),
        now: Instant,
        read: impl FnOnce() -> Program,
    ) -> Arc<Program> {
        if let Some(known) = self.windows.get_mut(&window) {
            if known.program.full_path.is_some()
                || now.saturating_duration_since(known.read) < PROGRAM_RETRY
            {
                known.seen = now;
                return known.program.clone();
            }
        }
        if self.windows.len() >= 256 {
            let is_open = |known: &KnownProgram| {
                now.saturating_duration_since(known.seen) < Duration::from_secs(10)
            };
            self.windows.retain(|_, known| is_open(known));
        }
        let program = Arc::new(read());
        self.windows
            .insert(window, KnownProgram { program: program.clone(), read: now, seen: now });
        program
    }
}

/// The program a window belongs to; `None` for LumaClip's own windows.
fn program_of(hwnd: HWND) -> Option<Arc<Program>> {
    static CACHE: OnceLock<Mutex<ProgramCache>> = OnceLock::new();
    let mut pid = 0u32;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    let mut cache = match CACHE.get_or_init(Mutex::default).lock() {
        Ok(cache) => cache,
        Err(poisoned) => poisoned.into_inner(),
    };
    Some(cache.lookup((hwnd.0 as isize, thread, pid), Instant::now(), || {
        let full_path = unsafe { query_process_image_path(pid) };
        let exe_name = full_path
            .as_deref()
            .and_then(|p| Path::new(p).file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| UNKNOWN_EXE_NAME.into());
        Program { pid, exe_name, full_path }
    }))
}

/// Windows' own programs, which nobody looks for in a list of programs.
const PARTS_OF_WINDOWS: &[&str] = &[
    "explorer.exe",
    "applicationframehost.exe",
    "lockapp.exe",
    "searchhost.exe",
    "shellexperiencehost.exe",
    "startmenuexperiencehost.exe",
    "systemsettings.exe",
    "textinputhost.exe",
];

/// A program that has a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramWithWindow {
    /// What people know it by.
    pub name: String,
    /// The whole path of its file.
    pub path: String,
}

/// The programs that have a window, to choose one from: the one that is on top first, each
/// once, without LumaClip. Minimised ones too: a game that fills the screen is minimised
/// while somebody looks at this list.
///
/// Reads files to find the names, so it is not for a thread that something waits for.
pub fn programs_with_windows() -> Vec<ProgramWithWindow> {
    unsafe extern "system" fn collect(hwnd: HWND, windows: LPARAM) -> BOOL {
        (*(windows.0 as *mut Vec<HWND>)).push(hwnd);
        BOOL(1)
    }
    let mut windows: Vec<HWND> = Vec::with_capacity(256);
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut windows as *mut Vec<HWND> as isize));
    }
    windows.retain(|&hwnd| {
        let is_visible = unsafe { IsWindowVisible(hwnd).as_bool() };
        is_visible
            && !is_cloaked(hwnd)
            && ex_style(hwnd) & WS_EX_TOOLWINDOW.0 == 0
            && !window_title(hwnd).is_empty()
    });
    to_choose_from(windows.into_iter().filter_map(program_of))
        .into_iter()
        .map(|(exe_name, path)| ProgramWithWindow {
            name: names::program_display_name(&exe_name, Some(&path)),
            path,
        })
        .collect()
}

/// Name and path of each program's file, once. A program that Windows does not name is left
/// out: an entry for it in a list would count for every other one of that kind.
fn to_choose_from(programs: impl Iterator<Item = Arc<Program>>) -> Vec<(String, String)> {
    let mut chosen: Vec<(String, String)> = Vec::new();
    for program in programs {
        let Some(path) = &program.full_path else {
            continue;
        };
        let is = |name: &&str| program.exe_name.eq_ignore_ascii_case(name);
        if PARTS_OF_WINDOWS.iter().any(is) || is(&"LumaClip.exe") {
            continue;
        }
        if !chosen.iter().any(|(_, known)| known.eq_ignore_ascii_case(path)) {
            chosen.push((program.exe_name.clone(), path.clone()));
        }
    }
    chosen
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
    let lies_in = |folders: &[&str]| folders.iter().any(|folder| lower.contains(folder));
    lies_in(KNOWN_GAME_PATH_MARKERS) && !lies_in(LIBRARY_TOOL_MARKERS)
}

fn is_from_a_game_library(exe_name: &str, full_path: Option<&str>) -> bool {
    full_path.is_some_and(is_known_game_path)
        || KNOWN_GAME_EXES.iter().any(|game| game.eq_ignore_ascii_case(exe_name))
}

fn is_emulator(exe_name: &str) -> bool {
    let lower = exe_name.to_ascii_lowercase();
    EMULATOR_EXE_STARTS.iter().any(|start| lower.starts_with(start))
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
/// [`UI_FRAMEWORK_RECHECK_NEW`], an older one stands.
const UI_FRAMEWORK_SETTLED_AFTER: std::time::Duration = std::time::Duration::from_secs(10);
const UI_FRAMEWORK_RECHECK_NEW: std::time::Duration = std::time::Duration::from_secs(1);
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
/// recorder asks afresh at that moment ([`still_looks_like_a_game`], through
/// [`GameQualifier::admit_confirmed`]). Once it is the game, the answer decides nothing
/// any more, so the game is not looked at again and again.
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
            let age = now.saturating_duration_since(known.checked);
            let stands = if known.is_ui_framework {
                age < UI_FRAMEWORK_RECHECK_YES
            } else {
                age < UI_FRAMEWORK_RECHECK_NEW
                    || known.checked.saturating_duration_since(known.first_seen)
                        >= UI_FRAMEWORK_SETTLED_AFTER
            };
            if stands {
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

/// For the moment a window is about to become the game: a window that only looks like one
/// is asked once more, and not answered from memory, whether it is a desktop program.
pub fn still_looks_like_a_game(window: &ForegroundWindowInfo) -> bool {
    window.is_known_game
        || is_emulator(&window.exe_name)
        || !desktop_ui_framework_now(window.pid, window.full_path.as_deref())
}

/// [`has_desktop_ui_framework`], asked now and not answered from memory.
fn desktop_ui_framework_now(pid: u32, full_path: Option<&str>) -> bool {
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

/// How a window sits on its monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// All of the monitor, with no title bar to be seen: a game, or a film.
    FullScreen,
    /// The way any program fills the screen: with a title bar, through Windows' maximise
    /// button, or only as far as the taskbar.
    Maximised,
    InAWindow,
}

/// `work_area` is the monitor without the taskbar. It is the whole monitor where there is
/// no taskbar, or one that hides itself: there a maximised window is as large as a game's,
/// and only its frame tells them apart.
pub fn placement_of(window: RECT, monitor: RECT, work_area: RECT, style: u32) -> Placement {
    let area = |r: RECT| {
        (r.right - r.left).max(0) as f64 * (r.bottom - r.top).max(0) as f64
    };
    let covered = |r: RECT| area(intersection(window, r));
    let taskbar = area(monitor) - area(work_area);
    let taskbar_covered = covered(monitor) - covered(work_area);
    let reaches_only_the_taskbar = taskbar > 0.0 && taskbar_covered < taskbar / 2.0;

    let fills_the_monitor = area(monitor) > 0.0 && covered(monitor) >= 0.95 * area(monitor);
    let fills_the_work_area = area(work_area) > 0.0 && covered(work_area) >= 0.99 * area(work_area);
    if !fills_the_monitor && !fills_the_work_area {
        return Placement::InAWindow;
    }
    let has = |bits: u32| style & bits == bits;
    // A game's window can carry a leftover "maximised" mark: some programs (Minecraft)
    // keep it when a maximised window goes full screen. They lose the frame, though.
    let has_a_frame = has(WS_CAPTION.0) || has(WS_MAXIMIZE.0 | WS_THICKFRAME.0);
    // Older games can keep the frame: Direct3D 9 makes their window exactly as large as the
    // monitor, draws over all of it and leaves its style alone. A desktop program with a
    // window of that size has it maximised, and Windows marks it so.
    let is_drawn_over = window == monitor && !has(WS_MAXIMIZE.0);
    if (has_a_frame && !is_drawn_over) || reaches_only_the_taskbar {
        Placement::Maximised
    } else {
        Placement::FullScreen
    }
}

fn intersection(a: RECT, b: RECT) -> RECT {
    RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    }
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

/// Accepts borderless, fullscreen, and windowed games `>= 800x600`. A program that the
/// user lists as a game may be smaller, see [`classify_likely_game`].
pub fn is_windowed_game_rect(width: i32, height: i32) -> bool {
    width >= 800 && height >= 600
}

/// What the decision has to know about a window and its program. Plain values, so that
/// every case can be tried in a test.
#[derive(Debug, Clone, Copy)]
pub struct WindowFacts<'a> {
    pub exe_name: &'a str,
    pub full_path: Option<&'a str>,
    pub title: &'a str,
    pub width: i32,
    pub height: i32,
    pub placement: Placement,
    pub is_overlay: bool,
    /// Privacy Guard hides this window.
    pub is_private: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// The user listed the program as a game, or a game library installed it.
    Strong,
    /// It fills the screen without a title bar, and nothing speaks against it.
    Weak,
}

/// Why a window is not taken for a game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotAGame {
    Private,
    Ignored,
    /// A browser, a launcher, a video player: on the built-in list.
    KnownProgram,
    PartOfWindows,
    /// Windows does not say which program it is, and it has no title either.
    Nameless,
    TooSmall,
    Overlay,
    /// It starts a game, but is not the game.
    Launcher,
    /// It is built like a desktop program: a web view, Qt and the like.
    DesktopProgram,
    Maximised,
    InAWindow,
}

impl NotAGame {
    /// For the user, about a program that fills the screen.
    fn sentence(self, name: &str) -> String {
        match self {
            NotAGame::Private => {
                format!("{name} is on your list \"Keep private windows out of clips\".")
            }
            NotAGame::Ignored => format!("{name} is on your list \"Never record these games\"."),
            NotAGame::PartOfWindows => format!("{name} is a part of Windows."),
            NotAGame::Nameless => "Windows does not say which program this is.".into(),
            NotAGame::Launcher => format!("{name} starts a game. The game itself is not open yet."),
            NotAGame::DesktopProgram => format!("{name} looks like a desktop app, not like a game."),
            NotAGame::Maximised => format!("{name} is maximised, not full screen."),
            NotAGame::KnownProgram
            | NotAGame::TooSmall
            | NotAGame::Overlay
            | NotAGame::InAWindow => format!("{name} is not a game."),
        }
    }
}

/// Decides whether a window is a game. Everything that takes a window for a game asks here.
///
/// Privacy Guard and the user's own lists come first. A program that a game library
/// installed is a game, in a window and full screen, however it is built. For any other
/// program the only sign is a window that fills the screen without a title bar. A film
/// looks like that too, so there whatever speaks for a desktop program decides against it.
/// A maximised window is no sign at all: every program can be maximised.
///
/// `has_ui_framework` is asked last, and only when its answer decides: it is costly.
pub fn classify_likely_game(
    window: &WindowFacts<'_>,
    lists: GameLists<'_>,
    has_ui_framework: impl FnOnce() -> bool,
) -> Result<Evidence, NotAGame> {
    let WindowFacts { exe_name, full_path, .. } = *window;
    let is_large_enough = is_windowed_game_rect(window.width, window.height);
    let is_full_screen = window.placement == Placement::FullScreen;

    if window.is_private {
        return Err(NotAGame::Private);
    }
    if is_user_ignored_exe(exe_name, full_path, lists.ignored) {
        return Err(NotAGame::Ignored);
    }
    // The user's word beats everything below, which can be wrong about a game. Only its
    // size still counts, so that the splash screen of such a program is not recorded. It
    // may be as small as the window of an old game: 640 x 480.
    if is_user_forced_exe(exe_name, full_path, lists.forced) {
        return if window.width >= 640 && window.height >= 480 {
            Ok(Evidence::Strong)
        } else {
            Err(NotAGame::TooSmall)
        };
    }
    if is_non_game_exe(exe_name) {
        return Err(NotAGame::KnownProgram);
    }
    if full_path.is_some_and(is_system_app_path) {
        return Err(NotAGame::PartOfWindows);
    }
    if full_path.is_none() && window.title.trim().is_empty() {
        return Err(NotAGame::Nameless);
    }
    if !is_large_enough {
        return Err(NotAGame::TooSmall);
    }
    if window.is_overlay {
        return Err(NotAGame::Overlay);
    }
    if is_from_a_game_library(exe_name, full_path) {
        // Many games bring a launcher of their own, in the same folder.
        let is_launcher = exe_name.to_ascii_lowercase().contains("launcher");
        return if is_launcher && !is_full_screen {
            Err(NotAGame::Launcher)
        } else {
            Ok(Evidence::Strong)
        };
    }
    match window.placement {
        Placement::InAWindow => Err(NotAGame::InAWindow),
        Placement::Maximised => Err(NotAGame::Maximised),
        Placement::FullScreen if !is_emulator(exe_name) && has_ui_framework() => {
            Err(NotAGame::DesktopProgram)
        }
        Placement::FullScreen => Ok(Evidence::Weak),
    }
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

/// The monitor this window is on, as a part of the desktop.
pub(crate) fn monitor_area(hwnd: HWND) -> Option<RECT> {
    let mut info =
        MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut info).as_bool().then_some(info.rcMonitor)
    }
}

/// Whether nothing beside this window can be seen on its monitor.
pub(crate) fn fills_its_screen(hwnd: HWND) -> bool {
    size_and_placement(hwnd).2 == Placement::FullScreen
}

/// Whether the window in front is one that Privacy Guard hides.
pub(crate) fn a_private_window_is_in_front(privacy: &PrivacyGuardConfig) -> bool {
    let hwnd = unsafe { GetForegroundWindow() };
    program_of(hwnd).is_some_and(|program| {
        private_name(privacy, &program.exe_name, &window_title(hwnd)).is_some()
    })
}

fn size_and_placement(hwnd: HWND) -> (i32, i32, Placement) {
    let mut window = RECT::default();
    let mut monitor = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if GetWindowRect(hwnd, &mut window).is_err() {
            return (0, 0, Placement::InAWindow);
        }
        let (width, height) =
            ((window.right - window.left).max(0), (window.bottom - window.top).max(0));
        let nearest = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if nearest.is_invalid() || !GetMonitorInfoW(nearest, &mut monitor).as_bool() {
            return (width, height, Placement::InAWindow);
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        (width, height, placement_of(window, monitor.rcMonitor, monitor.rcWork, style))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_of_running_programs_names_each_once_and_no_part_of_windows() {
        let program = |pid: u32, path: Option<&str>| {
            Arc::new(Program {
                pid,
                exe_name: path.map_or(UNKNOWN_EXE_NAME, |p| p.rsplit('\\').next().unwrap()).into(),
                full_path: path.map(Into::into),
            })
        };
        let open = [
            program(1, Some(r"C:\Program Files\LumaClip\LumaClip.exe")),
            program(2, Some(r"D:\Games\Cloud\CloudHopper.exe")),
            program(3, Some(r"C:\Windows\explorer.exe")),
            program(4, None),
            program(5, Some(r"C:\Apps\Discord.exe")),
            program(2, Some(r"d:\games\cloud\cloudhopper.exe")),
            // The same name in another folder is another program.
            program(6, Some(r"E:\Old\CloudHopper.exe")),
        ];
        let paths: Vec<String> = to_choose_from(open.into_iter()).into_iter().map(|(_, path)| path).collect();
        assert_eq!(
            paths,
            [r"D:\Games\Cloud\CloudHopper.exe", r"C:\Apps\Discord.exe", r"E:\Old\CloudHopper.exe"]
        );
    }

    #[test]
    fn the_desktop_framework_check_is_not_repeated_on_every_poll() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        const GAME: &str = r"C:\Games\g.exe";

        // A game (the answer is always "no"), polled four times a second.
        let checks = std::cell::Cell::new(0u32);
        let mut cache = UiFrameworkCache::default();
        let poll = |cache: &mut UiFrameworkCache, pid: u32, path: &str, ms: u64| {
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
        // One more look, and then never again: it is a game, and stays one.
        for ms in (10_000..130_000).step_by(250) {
            assert!(!poll(&mut cache, 7, GAME, ms));
        }
        assert_eq!(checks.get(), 10 + 1, "480 polls in those two minutes");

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
        let poll = |gate: &mut GameQualifier, ms: u64, trusted: bool, still_a_game: bool| {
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

    const NO_LISTS: GameLists<'static> = GameLists { ignored: &[], forced: &[] };

    /// A program that fills a 1920x1080 monitor the way a game does.
    fn full_screen<'a>(exe_name: &'a str, full_path: Option<&'a str>) -> WindowFacts<'a> {
        WindowFacts {
            exe_name,
            full_path,
            title: "Some Title",
            width: 1920,
            height: 1080,
            placement: Placement::FullScreen,
            is_overlay: false,
            is_private: false,
        }
    }

    fn decide(window: WindowFacts<'_>, has_ui_framework: bool) -> Result<Evidence, NotAGame> {
        classify_likely_game(&window, NO_LISTS, || has_ui_framework)
    }

    #[test]
    fn the_right_window_is_the_game_and_nothing_else_is() {
        use NotAGame::*;
        use Placement::{FullScreen, InAWindow as Windowed, Maximised as Max};
        const NATIVE: bool = false;
        const WEB_OR_QT: bool = true;
        const GAME: Result<Evidence, NotAGame> = Ok(Evidence::Strong);
        const LOOKS_LIKE_ONE: Result<Evidence, NotAGame> = Ok(Evidence::Weak);
        for (what, path, placement, built_with, expected) in [
            // Browsers in full screen: F11, a video.
            ("Chrome", r"C:\Program Files\Google\Chrome\Application\chrome.exe", FullScreen, NATIVE, Err(KnownProgram)),
            ("LibreWolf", r"C:\Program Files\LibreWolf\librewolf.exe", FullScreen, WEB_OR_QT, Err(KnownProgram)),
            ("a browser nobody listed", r"C:\Program Files\Browser\browser.exe", FullScreen, WEB_OR_QT, Err(DesktopProgram)),
            // Maximised, with or without a taskbar on that screen.
            ("a mail program", r"C:\Program Files\Mail\mail.exe", Max, NATIVE, Err(Maximised)),
            ("an editor", r"C:\Program Files\Editor\editor.exe", Max, WEB_OR_QT, Err(Maximised)),
            ("an editor in a window", r"C:\Program Files\Editor\editor.exe", Windowed, NATIVE, Err(InAWindow)),
            // Another computer's screen.
            ("Remote Desktop", r"C:\Program Files\Remote Desktop\msrdc.exe", FullScreen, NATIVE, Err(KnownProgram)),
            ("AnyDesk", r"C:\Program Files (x86)\AnyDesk\AnyDesk.exe", FullScreen, NATIVE, Err(KnownProgram)),
            // Films and slides.
            ("VLC", r"C:\Program Files\VideoLAN\VLC\vlc.exe", FullScreen, WEB_OR_QT, Err(KnownProgram)),
            ("Media Player Classic", r"C:\Program Files\MPC-HC\mpc-hc64.exe", FullScreen, NATIVE, Err(KnownProgram)),
            ("a Qt player nobody listed", r"C:\Program Files\Player\player.exe", FullScreen, WEB_OR_QT, Err(DesktopProgram)),
            ("a slide show", r"C:\Program Files\Microsoft Office\root\Office16\POWERPNT.EXE", FullScreen, NATIVE, Err(KnownProgram)),
            // What a game library installed is a game, however it is built and shown.
            ("a Chromium game from Steam", r"D:\SteamLibrary\steamapps\common\Omori\OMORI.exe", FullScreen, WEB_OR_QT, GAME),
            ("the same in a window", r"D:\SteamLibrary\steamapps\common\Omori\OMORI.exe", Windowed, WEB_OR_QT, GAME),
            ("a Qt game from Steam", r"D:\SteamLibrary\steamapps\common\Qtgame\qtgame.exe", Max, WEB_OR_QT, GAME),
            ("a game with a title bar", r"C:\Program Files\Epic Games\Fortnite\FortniteGame.exe", Windowed, NATIVE, GAME),
            ("Overwatch", r"C:\Program Files (x86)\Overwatch\_retail_\Overwatch.exe", Windowed, NATIVE, GAME),
            ("a game from itch", r"C:\Users\me\AppData\Roaming\itch\apps\celeste\Celeste.exe", Windowed, NATIVE, GAME),
            ("Roblox", r"C:\Users\me\AppData\Local\Roblox\Versions\version-1\RobloxPlayerBeta.exe", Max, WEB_OR_QT, GAME),
            ("Minecraft", r"C:\Users\me\AppData\Roaming\.minecraft\runtime\jre\bin\javaw.exe", Max, NATIVE, GAME),
            // From anywhere else, only what fills the screen like a game does.
            ("a borderless game", r"C:\Games\Foo\foo.exe", FullScreen, NATIVE, LOOKS_LIKE_ONE),
            ("a game with a title bar from no library", r"C:\Games\Foo\foo.exe", Windowed, NATIVE, Err(InAWindow)),
            ("Java from somewhere", r"C:\Program Files\Java\bin\javaw.exe", FullScreen, NATIVE, LOOKS_LIKE_ONE),
            // An emulator is playing when it fills the screen, not while it shows its list.
            ("Dolphin", r"C:\Emulators\Dolphin\Dolphin.exe", FullScreen, WEB_OR_QT, LOOKS_LIKE_ONE),
            ("PCSX2", r"C:\Emulators\PCSX2\pcsx2-qt.exe", FullScreen, WEB_OR_QT, LOOKS_LIKE_ONE),
            ("Dolphin's list of games", r"C:\Emulators\Dolphin\Dolphin.exe", Max, WEB_OR_QT, Err(Maximised)),
            // Other things that game libraries install.
            ("a game's own launcher", r"D:\SteamLibrary\steamapps\common\Warframe\Tools\Launcher.exe", Windowed, WEB_OR_QT, Err(Launcher)),
            ("the League client", r"C:\Riot Games\League of Legends\LeagueClientUx.exe", Windowed, WEB_OR_QT, Err(KnownProgram)),
            ("League itself", r"C:\Riot Games\League of Legends\Game\League of Legends.exe", Windowed, NATIVE, GAME),
            ("the Rockstar launcher", r"C:\Program Files\Rockstar Games\Launcher\Launcher.exe", Max, WEB_OR_QT, Err(Maximised)),
            ("Wallpaper Engine", r"C:\Steam\steamapps\common\wallpaper_engine\bin\ui32.exe", Windowed, WEB_OR_QT, Err(InAWindow)),
            ("Unreal's editor", r"C:\Program Files\Epic Games\UE_5.6\Engine\Binaries\Win64\UnrealEditor.exe", Max, NATIVE, Err(KnownProgram)),
            ("a part of Windows", r"C:\Windows\SystemApps\Some.App\SomeApp.exe", FullScreen, NATIVE, Err(PartOfWindows)),
        ] {
            let exe_name = path.rsplit('\\').next().unwrap();
            let window = WindowFacts { placement, ..full_screen(exe_name, Some(path)) };
            assert_eq!(decide(window, built_with), expected, "{what}");
        }
    }

    #[test]
    fn what_a_program_is_built_with_is_looked_up_only_when_it_decides() {
        for (path, placement) in [
            (r"D:\SteamLibrary\steamapps\common\EldenRing\eldenring.exe", Placement::FullScreen),
            (r"C:\Program Files\Editor\editor.exe", Placement::Maximised),
            (r"C:\Program Files\Editor\editor.exe", Placement::InAWindow),
            (r"C:\Program Files\VideoLAN\VLC\vlc.exe", Placement::FullScreen),
        ] {
            let exe_name = path.rsplit('\\').next().unwrap();
            let window = WindowFacts { placement, ..full_screen(exe_name, Some(path)) };
            let _ = classify_likely_game(&window, NO_LISTS, || panic!("{path} was looked at"));
        }
    }

    #[test]
    fn a_window_that_windows_does_not_name_needs_a_title() {
        // Games with an anti-cheat do not let themselves be asked.
        let protected = WindowFacts { title: "VALORANT  ", ..full_screen(UNKNOWN_EXE_NAME, None) };
        assert_eq!(decide(protected, false), Ok(Evidence::Weak));
        let nameless = WindowFacts { title: "  ", ..protected };
        assert_eq!(decide(nameless, false), Err(NotAGame::Nameless));
    }

    #[test]
    fn a_splash_screen_and_an_overlay_are_not_the_game() {
        let game = full_screen(
            "game.exe",
            Some(r"D:\SteamLibrary\steamapps\common\MyGame\game.exe"),
        );
        let splash = WindowFacts { width: 640, height: 480, placement: Placement::InAWindow, ..game };
        assert_eq!(decide(splash, false), Err(NotAGame::TooSmall));
        assert_eq!(decide(WindowFacts { is_overlay: true, ..game }, false), Err(NotAGame::Overlay));

        // See-through is a sign of an overlay, except for a game from a library.
        assert!(is_overlay_window_style(WS_EX_LAYERED.0, false));
        assert!(!is_overlay_window_style(WS_EX_LAYERED.0, true));
        assert!(is_overlay_window_style(WS_EX_NOACTIVATE.0, true));
        assert!(is_overlay_window_style(WS_EX_TRANSPARENT.0, true));
        assert!(is_overlay_window_style(WS_EX_TOOLWINDOW.0, true));
    }

    #[test]
    fn the_users_own_list_beats_everything_but_the_ignore_list_and_privacy() {
        let forced = vec!["  MyQtGame.exe ".to_string(), "chrome.exe".to_string()];
        let ignored = vec!["MYQTGAME.EXE".to_string()];
        let decide = |window: WindowFacts<'_>, ignored: &[String], forced: &[String]| {
            classify_likely_game(&window, GameLists { ignored, forced }, || true)
        };
        // In a window, from no library, built with Qt, drawn like an overlay.
        let window = WindowFacts {
            width: 1280,
            height: 720,
            placement: Placement::InAWindow,
            is_overlay: true,
            ..full_screen("myqtgame.exe", Some(r"E:\Stuff\MyQtGame\myqtgame.exe"))
        };
        assert!(decide(window, &[], &[]).is_err());
        assert_eq!(decide(window, &[], &forced), Ok(Evidence::Strong));
        // Also a program that is on the built-in list.
        assert_eq!(decide(full_screen("chrome.exe", None), &[], &forced), Ok(Evidence::Strong));

        assert_eq!(decide(window, &ignored, &forced), Err(NotAGame::Ignored));
        let private = WindowFacts { is_private: true, ..window };
        assert_eq!(decide(private, &[], &forced), Err(NotAGame::Private));
        // Many old games have a small window. A splash screen is smaller still.
        let old_game = WindowFacts { width: 640, height: 480, ..window };
        assert_eq!(decide(old_game, &[], &forced), Ok(Evidence::Strong));
        let splash = WindowFacts { width: 640, height: 360, ..window };
        assert_eq!(decide(splash, &[], &forced), Err(NotAGame::TooSmall));
        // The ignore list also beats a game library.
        let steam = r"D:\SteamLibrary\steamapps\common\App\wallpaper_app.exe";
        let app = full_screen("wallpaper_app.exe", Some(steam));
        assert_eq!(decide(app, &["Wallpaper_App.exe".into()], &[]), Err(NotAGame::Ignored));

        assert!(is_user_forced_exe("MyQtGame.exe", None, &forced));
        assert!(!is_user_forced_exe("other.exe", None, &forced));
    }

    #[test]
    fn a_maximised_window_is_told_from_a_full_screen_one() {
        let rect = |left, top, right, bottom| RECT { left, top, right, bottom };
        let monitor = rect(0, 0, 2560, 1440);
        let with_taskbar = rect(0, 0, 2560, 1392);
        let no_taskbar = monitor;
        const POPUP: u32 = 0x8000_0000;
        let ordinary = WS_CAPTION.0 | WS_THICKFRAME.0;
        // A maximised window reaches over the edges by the width of its frame.
        let maximised = rect(-8, -8, 2568, 1400);
        let maximised_no_taskbar = rect(-8, -8, 2568, 1448);

        for (what, window, work_area, style, expected) in [
            ("a borderless game", monitor, with_taskbar, POPUP, Placement::FullScreen),
            ("the same, no taskbar", monitor, no_taskbar, POPUP, Placement::FullScreen),
            ("a game one row short", rect(0, 0, 2560, 1439), with_taskbar, POPUP, Placement::FullScreen),
            ("a game across three screens", rect(-2560, 0, 5120, 1440), with_taskbar, POPUP, Placement::FullScreen),
            ("a game that was maximised before (Minecraft)", monitor, no_taskbar, POPUP | WS_MAXIMIZE.0, Placement::FullScreen),
            ("maximised", maximised, with_taskbar, ordinary | WS_MAXIMIZE.0, Placement::Maximised),
            ("maximised, no taskbar", maximised_no_taskbar, no_taskbar, ordinary | WS_MAXIMIZE.0, Placement::Maximised),
            ("maximised, draws its own title bar", maximised_no_taskbar, no_taskbar, WS_THICKFRAME.0 | WS_MAXIMIZE.0, Placement::Maximised),
            ("an old game that keeps its frame (Direct3D 9)", monitor, with_taskbar, ordinary, Placement::FullScreen),
            ("the same, no taskbar", monitor, no_taskbar, ordinary, Placement::FullScreen),
            ("maximised to exactly that size", monitor, no_taskbar, ordinary | WS_MAXIMIZE.0, Placement::Maximised),
            ("a title bar that fills the screen", rect(0, 0, 2560, 1439), no_taskbar, ordinary, Placement::Maximised),
            ("a window larger than the screen", rect(-8, -31, 2568, 1448), with_taskbar, ordinary, Placement::Maximised),
            ("no title bar, but the taskbar stays free", with_taskbar, with_taskbar, POPUP, Placement::Maximised),
            ("a window", rect(200, 200, 2000, 1300), with_taskbar, ordinary, Placement::InAWindow),
            ("half of the screen", rect(0, 0, 1280, 1392), with_taskbar, ordinary, Placement::InAWindow),
            ("a borderless window", rect(320, 180, 2240, 1260), with_taskbar, POPUP, Placement::InAWindow),
        ] {
            assert_eq!(placement_of(window, monitor, work_area, style), expected, "{what}");
        }
        // A taskbar that takes more than a twentieth of a small screen.
        let small = rect(0, 0, 1366, 768);
        let small_work_area = rect(0, 0, 1366, 720);
        let window = rect(-8, -8, 1374, 728);
        assert_eq!(
            placement_of(window, small, small_work_area, ordinary | WS_MAXIMIZE.0),
            Placement::Maximised
        );
        // Windows could not say how large the monitor is.
        let nothing = RECT::default();
        assert_eq!(placement_of(monitor, nothing, nothing, POPUP), Placement::InAWindow);
    }

    #[test]
    fn the_user_is_told_why_a_program_is_not_a_game() {
        assert_eq!(
            NotAGame::Maximised.sentence("Notepad++"),
            "Notepad++ is maximised, not full screen."
        );
        assert_eq!(NotAGame::KnownProgram.sentence("Google Chrome"), "Google Chrome is not a game.");
    }

    /// Prints what is decided about the windows that are open at this moment, and how long
    /// one look takes: `cargo test -p lumaclip-daemon what_is_open -- --ignored --nocapture`
    #[test]
    #[ignore = "looks at the windows that are open on this computer"]
    fn what_is_open_right_now() {
        let privacy = PrivacyGuardConfig::default();
        let everywhere = RECT { left: -30_000, top: -30_000, right: 30_000, bottom: 30_000 };
        println!("The game: {:#?}", find_active_game_window(&privacy, NO_LISTS));
        println!("Passed over: {:#?}", why_not_a_game(&privacy, NO_LISTS));
        println!("Private and on screen: {:?}", private_window_in(everywhere, &privacy));
        let start = Instant::now();
        for _ in 0..100 {
            find_active_game_window(&privacy, NO_LISTS);
        }
        println!("One look at all {} windows: {:?}", open_windows().len(), start.elapsed() / 100);
    }

    #[test]
    fn a_windows_program_is_read_once() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let read = std::cell::Cell::new(0u32);
        let mut cache = ProgramCache::default();
        let look = |cache: &mut ProgramCache, window, ms, path: Option<&str>| {
            cache.lookup(window, at(ms), || {
                read.set(read.get() + 1);
                Program { pid: 7, exe_name: "a.exe".into(), full_path: path.map(Into::into) }
            })
        };
        // Four times a second for an hour.
        for ms in (0..3_600_000).step_by(250) {
            let program = look(&mut cache, (100, 1, 7), ms, Some(r"C:\a.exe"));
            assert_eq!(program.full_path.as_deref(), Some(r"C:\a.exe"));
        }
        assert_eq!(read.get(), 1);
        // A new window, and one whose number came back in another process.
        look(&mut cache, (101, 1, 7), 3_600_000, Some(r"C:\a.exe"));
        look(&mut cache, (100, 9, 8), 3_600_000, Some(r"C:\b.exe"));
        assert_eq!(read.get(), 3);

        // A program that could not be read is asked again now and then.
        read.set(0);
        for ms in (0..20_000).step_by(250) {
            look(&mut cache, (200, 1, 9), ms, None);
        }
        assert_eq!(read.get(), 4, "80 polls in 20 seconds");

        // Windows that are gone are forgotten.
        for n in 0..1_000 {
            look(&mut cache, (1_000 + n, 1, 7), 4_000_000 + n as u64 * 1_000, Some("x"));
        }
        assert!(cache.windows.len() <= 256);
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
            let lists = GameLists { ignored, forced: &[] };
            classify_likely_game(&full_screen("javaw.exe", Some(path)), lists, || false).is_ok()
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
        let lists = GameLists { ignored: &ignored, forced: &forced };
        assert_eq!(
            classify_likely_game(&full_screen("launcher.exe", Some(path)), lists, || false),
            Err(NotAGame::Ignored)
        );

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
            let path = format!("C:\\Program Files\\Vendor\\{exe}");
            assert_eq!(
                decide(full_screen(exe, Some(&path)), false),
                Err(NotAGame::KnownProgram),
                "{exe}"
            );
        }
    }

    #[test]
    fn a_games_folder_tells_that_a_library_installed_it() {
        for path in [
            r"D:\SteamLibrary\steamapps\common\EldenRing\eldenring.exe",
            r"C:\Program Files\Epic Games\Fortnite\FortniteGame.exe",
            r"C:\XboxGames\Halo Infinite\Content\HaloInfinite.exe",
            r"C:\Riot Games\VALORANT\live\VALORANT.exe",
            r"D:\GOG Games\Cyberpunk 2077\Cyberpunk2077.exe",
            r"D:\EA Games\Apex\r5apex.exe",
            r"C:\Ubisoft\Ubisoft Game Launcher\games\Siege\RainbowSix.exe",
            r"C:\Program Files (x86)\Battle.net\Overwatch\Overwatch.exe",
            r"C:\Program Files (x86)\World of Warcraft\_classic_era_\WowClassic.exe",
            "D:/SteamLibrary/steamapps/common/Game/game.exe",
        ] {
            assert!(is_known_game_path(path), "{path}");
        }
        for path in [
            r"C:\Program Files\Vendor\SomeUtility.exe",
            r"C:\Program Files (x86)\Steam\steamapps\common\SteamVR\bin\win64\vrmonitor.exe",
            r"C:\Program Files\Epic Games\UE_5.6\Engine\Binaries\Win64\UnrealFrontend.exe",
            r"C:\Riot Games\Riot Client\RiotClientElectron\Riot Client.exe",
        ] {
            assert!(!is_known_game_path(path), "{path}");
        }
        assert!(is_desktop_ui_framework_name("Qt6Core.dll"));
        assert!(is_desktop_ui_framework_name(r"C:\app\WebView2Loader.dll"));
        assert!(is_desktop_ui_framework_name("libcef.dll"));
        assert!(is_desktop_ui_framework_name("XUL.dll"));
    }
}
