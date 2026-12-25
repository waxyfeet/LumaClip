//! LumaClip's own files in the install folder: which ones they are, and replacing or removing
//! them as one step that can be undone.
//!
//! New files are unpacked into a subfolder first. Then the old ones are moved to another
//! subfolder and the new ones moved in. Until that is finished the old ones can come back, so
//! a file that cannot be replaced no longer leaves half a LumaClip behind.

use crate::bundle::BUNDLE_NOTICE_FILES;
use crate::*;
use std::fs;
use std::io;
use std::time::Duration;

/// Names the files setup put in the folder, one per line. An update and the uninstaller remove
/// those and leave everything else alone.
pub(crate) const INSTALLED_LIST: &str = "installed-files.txt";

const NEW_FILES: &str = ".setup-new";
const OLD_FILES: &str = ".setup-old";
/// In [`OLD_FILES`]: the new files are in place and the old ones only have to be deleted.
const FINISHED: &str = "finished";

/// The files of LumaClip that are in `dir` now: those on the list, and the names used before
/// there was a list.
pub(crate) fn own_files(dir: &Path) -> Vec<String> {
    let listed = fs::read_to_string(dir.join(INSTALLED_LIST))
        .map(|text| parse_installed_list(&text))
        .unwrap_or_default();
    let known = [
        APP_EXE_NAME,
        FFMPEG_EXE_NAME,
        FFPROBE_EXE_NAME,
        UNINSTALLER_EXE_NAME,
        LEGACY_STUDIO_EXE_NAME,
        LEGACY_DAEMON_EXE_NAME,
        INSTALLED_LIST,
    ];
    files_in(dir)
        .into_iter()
        .filter(|name| {
            let is = |other: &str| name.eq_ignore_ascii_case(other);
            listed.iter().any(|n| is(n))
                || known.iter().any(|n| is(n))
                || BUNDLE_NOTICE_FILES.iter().any(|n| is(n))
                || is_ffmpeg_library(name)
        })
        .collect()
}

/// `avcodec-62.dll` and the like. The number changes with the version of FFmpeg.
fn is_ffmpeg_library(name: &str) -> bool {
    const LIBRARIES: [&str; 8] = [
        "avcodec", "avdevice", "avfilter", "avformat", "avutil", "postproc", "swresample", "swscale",
    ];
    let name = name.to_ascii_lowercase();
    let Some((library, version)) = name.strip_suffix(".dll").and_then(|n| n.rsplit_once('-')) else {
        return false;
    };
    LIBRARIES.contains(&library)
        && !version.is_empty()
        && version.bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn installed_list_text(names: &[String]) -> String {
    format!(
        "# Setup put these files here. An update or the uninstaller removes them and nothing else.\r\n{}\r\n",
        names.join("\r\n")
    )
}

/// Only plain file names count, so that a list that was changed cannot lead out of the folder.
fn parse_installed_list(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#') && is_plain_file_name(line))
        .map(str::to_string)
        .collect()
}

pub(crate) fn is_plain_file_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', ':', '*', '?', '\0'])
}

/// The names of the files (not folders) directly in `dir`.
fn files_in(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect()
}

/// Whether the folder has a LumaClip in it, of any version. A setup that was cut off may have
/// left its program in the subfolder for the old files.
pub(crate) fn holds_lumaclip(dir: &Path) -> bool {
    let old = dir.join(OLD_FILES);
    let cut_off = old.is_dir() && !old.join(FINISHED).exists();
    [APP_EXE_NAME, LEGACY_STUDIO_EXE_NAME, LEGACY_DAEMON_EXE_NAME]
        .iter()
        .any(|exe| dir.join(exe).is_file() || (cut_off && old.join(exe).is_file()))
}

/// Tries for about a second: virus scanners look at a new file, and a program that has just
/// ended keeps its own for a moment.
fn with_retry(mut action: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    for _ in 0..7 {
        if action().is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    action()
}

pub(crate) fn remove_file_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

pub(crate) fn remove_file_with_retry(path: &Path) -> Result<()> {
    with_retry(|| remove_file_if_exists(path))
        .with_context(|| format!("{} could not be removed", path.display()))
}

/// Whether a program runs from this file, or something else keeps it open: Windows then
/// refuses to open it for writing.
pub(crate) fn is_in_use(file: &Path) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    fs::OpenOptions::new()
        .write(true)
        .open(file)
        .is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}

/// The subfolder the new files are unpacked in. It goes when this is dropped, and with it the
/// install folder if that was made for it and is still empty.
pub(crate) struct NewFiles {
    install_dir: PathBuf,
    dir_is_new: bool,
}

impl NewFiles {
    /// Makes the folder, which also shows whether files can be written there: before the
    /// LumaClip that is running is asked to quit for it.
    pub(crate) fn prepare(install_dir: &Path) -> Result<Self> {
        let new = Self {
            install_dir: install_dir.to_path_buf(),
            dir_is_new: !install_dir.exists(),
        };
        let _ = fs::remove_dir_all(new.dir());
        let probe = install_dir.join(".setup-test");
        fs::create_dir_all(install_dir)
            .and_then(|()| fs::create_dir(new.dir()))
            .and_then(|()| fs::write(&probe, b""))
            .and_then(|()| fs::remove_file(&probe))
            .with_context(|| {
                format!(
                    "Setup cannot write to {}. Please choose another folder",
                    install_dir.display()
                )
            })?;
        Ok(new)
    }

    pub(crate) fn dir(&self) -> PathBuf {
        self.install_dir.join(NEW_FILES)
    }

    pub(crate) fn names(&self) -> Vec<String> {
        files_in(&self.dir())
    }
}

impl Drop for NewFiles {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.dir());
        if self.dir_is_new {
            let _ = fs::remove_dir(&self.install_dir); // only goes when it is empty
        }
    }
}

/// LumaClip's old files, moved out of the way. Dropped without [`SetAside::finish`], it puts
/// them back and takes away what was moved in.
pub(crate) struct SetAside {
    install_dir: PathBuf,
    moved_out: Vec<String>,
    moved_in: Vec<String>,
    finished: bool,
}

impl SetAside {
    pub(crate) fn new(install_dir: &Path, names: &[String]) -> Result<Self> {
        let mut aside = Self {
            install_dir: install_dir.to_path_buf(),
            moved_out: Vec::new(),
            moved_in: Vec::new(),
            finished: false,
        };
        if names.is_empty() {
            return Ok(aside);
        }
        let old = install_dir.join(OLD_FILES);
        fs::create_dir_all(&old).with_context(|| format!("{} could not be made", old.display()))?;
        for name in names {
            with_retry(|| fs::rename(install_dir.join(name), old.join(name)))
                .with_context(|| format!("{name} is in use and cannot be replaced or removed"))?;
            aside.moved_out.push(name.clone());
        }
        Ok(aside)
    }

    pub(crate) fn bring_in(&mut self, new: &NewFiles) -> Result<()> {
        for name in new.names() {
            with_retry(|| fs::rename(new.dir().join(&name), self.install_dir.join(&name)))
                .with_context(|| format!("{name} could not be put in place"))?;
            self.moved_in.push(name);
        }
        Ok(())
    }

    /// The step is done: the old files are deleted. False if some are still in use.
    pub(crate) fn finish(mut self) -> bool {
        self.finished = true;
        let old = self.install_dir.join(OLD_FILES);
        if old.is_dir() {
            let _ = fs::write(old.join(FINISHED), b"");
            delete_old_files(&old);
        }
        !old.exists()
    }
}

impl Drop for SetAside {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        for name in &self.moved_in {
            let _ = with_retry(|| remove_file_if_exists(&self.install_dir.join(name)));
        }
        let old = self.install_dir.join(OLD_FILES);
        for name in &self.moved_out {
            let _ = with_retry(|| fs::rename(old.join(name), self.install_dir.join(name)));
        }
        let _ = fs::remove_dir(&old);
    }
}

/// The marker goes last, so that being cut off here never looks like an unfinished setup.
fn delete_old_files(old: &Path) {
    for name in files_in(old).iter().filter(|n| *n != FINISHED) {
        let _ = with_retry(|| remove_file_if_exists(&old.join(name)));
    }
    if files_in(old).iter().all(|n| n == FINISHED) {
        let _ = remove_file_if_exists(&old.join(FINISHED));
        let _ = fs::remove_dir(old);
    }
}

/// After a setup that was cut off (power, sign-out) while it replaced the files: puts the old
/// ones back, so that there is one whole LumaClip to go on from.
pub(crate) fn mend_interrupted_setup(install_dir: &Path) -> Result<()> {
    let old = install_dir.join(OLD_FILES);
    if !old.join(FINISHED).exists() {
        for name in files_in(&old) {
            with_retry(|| fs::rename(old.join(&name), install_dir.join(&name)))
                .with_context(|| format!("{name} is in use and cannot be replaced or removed"))?;
        }
    }
    delete_old_files(&old);
    if old.exists() {
        bail!("Files of an earlier setup are still in use. Please restart the PC and try again.");
    }
    Ok(())
}

/// What a setup that was cut off had unpacked.
pub(crate) fn remove_unpacked_files(install_dir: &Path) {
    let _ = fs::remove_dir_all(install_dir.join(NEW_FILES));
}
