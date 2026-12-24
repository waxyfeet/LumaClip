//! Which folder LumaClip goes in or is removed from, and the user's folders that setup looks
//! into besides that one.

use crate::files::holds_lumaclip;
use crate::*;
use std::ffi::c_void;
use std::fs;
use windows::core::GUID;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetSystemWindowsDirectoryW};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_Programs, FOLDERID_RoamingAppData,
    SHGetKnownFolderPath, KF_FLAG_DEFAULT,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstallPaths {
    pub(crate) install_dir: PathBuf,
    pub(crate) app_exe: PathBuf,
    pub(crate) uninstaller_exe: PathBuf,
}

impl InstallPaths {
    pub(crate) fn new(install_dir: PathBuf) -> Self {
        Self {
            app_exe: install_dir.join(APP_EXE_NAME),
            uninstaller_exe: install_dir.join(UNINSTALLER_EXE_NAME),
            install_dir,
        }
    }
}

/// The user's folders outside the install folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UserFolders {
    /// The Desktop. After it, if that is another one, the place where earlier versions put
    /// their shortcut.
    pub(crate) desktops: Vec<PathBuf>,
    /// "Programs" in the Start menu, likewise.
    pub(crate) programs: Vec<PathBuf>,
    /// %APPDATA% and %LOCALAPPDATA%, where LumaClip keeps its settings and the replay buffer.
    pub(crate) roaming: Option<PathBuf>,
    pub(crate) local: Option<PathBuf>,
}

impl UserFolders {
    pub(crate) fn resolve() -> Self {
        // Ask Windows where the Desktop and Start Menu really are. With OneDrive folder
        // backup the Desktop is not %USERPROFILE%\Desktop, and a shortcut written there
        // lands in a stray folder the user never sees. Earlier versions did that.
        let env = |name: &str| {
            std::env::var(name).ok().filter(|s| !s.trim().is_empty()).map(PathBuf::from)
        };
        let mut folders = Self {
            desktops: known_folder_path(&FOLDERID_Desktop).into_iter().collect(),
            programs: known_folder_path(&FOLDERID_Programs).into_iter().collect(),
            roaming: known_folder_path(&FOLDERID_RoamingAppData),
            local: known_folder_path(&FOLDERID_LocalAppData),
        };
        folders.add_earlier_places(env("USERPROFILE").as_deref(), env("APPDATA").as_deref());
        folders
    }

    pub(crate) fn add_earlier_places(&mut self, profile: Option<&Path>, roaming: Option<&Path>) {
        let desktop = profile.map(|p| p.join("Desktop"));
        let programs = roaming.map(|p| p.join(r"Microsoft\Windows\Start Menu\Programs"));
        for (places, earlier) in [(&mut self.desktops, desktop), (&mut self.programs, programs)] {
            if let Some(earlier) = earlier.filter(|e| !places.contains(e)) {
                places.push(earlier);
            }
        }
    }
}

fn known_folder_path(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let pwstr = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, HANDLE::default()).ok()?;
        let path = pwstr.to_string().ok().filter(|s| !s.trim().is_empty());
        CoTaskMemFree(Some(pwstr.0 as *const c_void));
        path.map(PathBuf::from)
    }
}

/// `C:\Windows`. Programs of Windows are started by their full path: a file of the same name
/// next to setup or in the current folder must not be taken for them.
pub(crate) fn windows_dir() -> Result<PathBuf> {
    folder_from(|buf| unsafe { GetSystemWindowsDirectoryW(buf) })
}

pub(crate) fn system32_dir() -> Result<PathBuf> {
    folder_from(|buf| unsafe { GetSystemDirectoryW(buf) })
}

fn folder_from(ask: impl Fn(Option<&mut [u16]>) -> u32) -> Result<PathBuf> {
    let mut buf = [0u16; 512];
    let len = ask(Some(&mut buf)) as usize;
    if len == 0 || len > buf.len() {
        bail!("The Windows folder was not found");
    }
    Ok(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

/// Where setup installs unless the user picks something else: the folder asked for with
/// `--dir`, then the one LumaClip is in now, then the usual one. A registered folder that no
/// longer has a LumaClip in it does not count.
pub(crate) fn choose_install_dir(
    asked: Option<PathBuf>,
    registered: Option<PathBuf>,
    usual: PathBuf,
) -> PathBuf {
    asked
        .or_else(|| registered.filter(|dir| holds_lumaclip(dir)))
        .unwrap_or(usual)
}

/// Which LumaClip to remove: the one in the folder asked for, the one this program sits next
/// to, the registered one, or one in the usual folder. `None` when there is none.
///
/// The folder this program is in counts only with a LumaClip in it: the uninstaller may have
/// been copied somewhere else, and that place is not LumaClip's to clean up. A registered
/// LumaClip counts even when its files are gone, so that its entry can still be removed.
pub(crate) fn choose_uninstall_dir(
    asked: Option<PathBuf>,
    own_dir: Option<PathBuf>,
    registered: Option<PathBuf>,
    usual: PathBuf,
) -> Option<PathBuf> {
    if asked.is_some() {
        return asked.filter(|dir| {
            holds_lumaclip(dir) || registered.is_some_and(|r| paths_refer_same_file(&r, dir))
        });
    }
    own_dir
        .filter(|dir| holds_lumaclip(dir))
        .or(registered)
        .or_else(|| Some(usual).filter(|dir| holds_lumaclip(dir)))
}

/// A folder that the user typed or passed, with its drive and written out in full. `D:` alone
/// stands for the drive here; to Windows it is the folder that a program used there last.
///
/// Anything else without its drive is refused. It would lead to a folder below the one that
/// setup was started from, mostly Downloads, and to another one the next time.
pub(crate) fn whole_path(typed: &Path) -> Result<PathBuf> {
    let is_drive = matches!(typed.as_os_str().as_encoded_bytes(), [letter, b':'] if letter.is_ascii_alphabetic());
    let dir = if is_drive { typed.join(r"\") } else { typed.to_path_buf() };
    if !dir.is_absolute() {
        bail!(
            "Please write the folder with its drive, like D:\\LumaClip. Setup does not know where \"{}\" is.",
            typed.display()
        );
    }
    std::path::absolute(&dir).with_context(|| format!("{} is not a folder", dir.display()))
}

/// Where to install when the user typed or passed `raw`. The folder is to be LumaClip's own: a
/// drive, or an existing folder that holds other things (`D:\Games`), gets a `LumaClip`
/// subfolder instead of being used directly.
pub(crate) fn normalize_install_dir(raw: &Path) -> Result<PathBuf> {
    let dir = whole_path(raw)?;
    let named_lumaclip = dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(APP_NAME));
    let is_previous_install = holds_lumaclip(&dir) || dir.join(UNINSTALLER_EXE_NAME).is_file();
    let is_drive = dir.parent().is_none();
    let has_other_content = fs::read_dir(&dir)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false);
    if (is_drive || has_other_content) && !named_lumaclip && !is_previous_install {
        Ok(dir.join(APP_NAME))
    } else {
        Ok(dir)
    }
}

/// The folder that the text in the window's install-folder box stands for. Empty text stays
/// empty (the install refuses it).
pub(crate) fn install_dir_from_text(text: &str) -> PathBuf {
    PathBuf::from(text.trim().trim_matches('"').trim())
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

/// The path in the one form Windows gives every file, for comparing. For a file that is gone,
/// its folder is looked up instead.
fn normalize_win_path_lower(p: &Path) -> String {
    let canon = fs::canonicalize(p)
        .or_else(|e| match (p.parent(), p.file_name()) {
            (Some(dir), Some(name)) => fs::canonicalize(dir).map(|dir| dir.join(name)),
            _ => Err(e),
        })
        .unwrap_or_else(|_| p.to_path_buf());
    let s = canon.to_string_lossy().to_lowercase();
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
