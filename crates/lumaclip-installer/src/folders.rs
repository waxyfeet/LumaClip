//! Which folder LumaClip goes in, and the paths and files in it.

use crate::registration::read_uninstall_install_location;
use crate::*;
use std::ffi::c_void;
use std::fs;
use std::time::Duration;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Programs, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstallPaths {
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

pub(crate) fn known_folder_path(id: &windows::core::GUID) -> Option<PathBuf> {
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
pub(crate) fn normalize_install_dir(raw: &Path) -> PathBuf {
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

pub(crate) fn default_install_dir() -> PathBuf {
    let local_appdata = std::env::var("LOCALAPPDATA").ok();
    let userprofile = std::env::var("USERPROFILE").ok();
    default_install_dir_from(local_appdata.as_deref(), userprofile.as_deref())
}

pub(crate) fn default_install_dir_from(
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

pub(crate) fn remove_installed_dlls(install_dir: &Path) -> Result<()> {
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

pub(crate) fn paths_refer_same_file(a: &Path, b: &Path) -> bool {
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

pub(crate) fn normalize_win_path_lower(p: &Path) -> String {
    let canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = canon.to_string_lossy().to_ascii_lowercase();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

pub(crate) fn is_path_inside_dir(file: &Path, dir: &Path) -> bool {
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

pub(crate) fn resolve_uninstall_target_dir(explicit_dir: Option<PathBuf>) -> PathBuf {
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

pub(crate) fn remove_file_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("Failed to remove {}", path.display())),
    }
}

pub(crate) fn remove_file_with_retry(path: &Path) -> Result<()> {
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

/// The folder that the text in the window's install-folder box stands for: what
/// [`perform_install`] will use, so the box can show it before the install starts. Empty
/// text stays empty (the install refuses it).
pub(crate) fn install_dir_from_text(text: &str) -> PathBuf {
    let cleaned = text.trim().trim_matches('"').trim();
    if cleaned.is_empty() {
        PathBuf::new()
    } else {
        normalize_install_dir(Path::new(cleaned))
    }
}
