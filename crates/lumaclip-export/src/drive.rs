//! Finishing, moving and deleting files while other programs look at them. A virus scanner, a
//! cloud drive or the search of Windows opens a new file as soon as it is there, and until it
//! lets go Windows refuses all three.

use anyhow::{Error, Result};
use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::Duration;

pub(crate) const FULL: &str =
    "The drive is full. Free some space and try again. The clip is as it was.";
pub(crate) const GONE: &str = "The clip, or the folder for the new file, is no longer there.";

/// Does `step` up to five times within a second, for as long as another program is in the way.
pub(crate) fn patiently<T>(mut step: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for wait_ms in [100, 200, 300, 400] {
        match step() {
            Err(e) if is_in_use(&e) => std::thread::sleep(Duration::from_millis(wait_ms)),
            done => return done,
        }
    }
    step()
}

/// Access denied, or a sharing or lock violation.
pub(crate) fn is_in_use(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

/// Waits until a file is on the drive and not only in Windows' memory: a power cut would
/// otherwise leave neither it nor what it replaced.
pub(crate) fn flush(path: &Path) -> Result<()> {
    patiently(|| std::fs::OpenOptions::new().write(true).open(path)?.sync_all()).map_err(not_finished)
}

pub(crate) fn rename(from: &Path, to: &Path) -> io::Result<()> {
    patiently(|| std::fs::rename(from, to))
}

/// Deletes a file of our own. One that will not go is in the log.
pub(crate) fn remove(path: &Path) {
    match patiently(|| std::fs::remove_file(path)) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            tracing::warn!("'{}' could not be deleted: {e}", path.display());
        }
        _ => {}
    }
}

/// What to tell the user when a new file could not be finished or given its name. What
/// Windows said is behind it, for the log.
pub(crate) fn not_finished(e: io::Error) -> Error {
    let why = match e.raw_os_error() {
        Some(32 | 33) => "Another program has the new file open and does not let go of it, so it was not kept. Try again in a moment. The clip is as it was.",
        Some(39 | 112) => FULL,
        _ if e.kind() == ErrorKind::NotFound => GONE,
        _ => "Windows did not let LumaClip finish the new file, so it was not kept. Try again in a moment. The clip is as it was.",
    };
    Error::new(e).context(why)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::PathBuf;

    /// What another program allows others to do with a file that it has open.
    const READ: u32 = 1;
    const WRITE: u32 = 2;

    fn new_file(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("lumaclip_files_{name}_{}", std::process::id()));
        std::fs::write(&path, b"new").unwrap();
        path
    }

    fn held(path: &Path, share: u32) -> std::fs::File {
        std::fs::OpenOptions::new().read(true).share_mode(share).open(path).unwrap()
    }

    /// Lets go of the file after a moment.
    fn for_a_moment(file: std::fs::File) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            drop(file);
        });
    }

    #[test]
    fn a_file_that_is_held_for_a_moment_is_flushed_moved_and_deleted_all_the_same() {
        let (file, moved) = (new_file("moment"), new_file("moved"));
        for_a_moment(held(&file, READ));
        flush(&file).unwrap();
        for_a_moment(held(&file, READ | WRITE));
        rename(&file, &moved).unwrap();
        assert!(!file.exists() && moved.exists());
        for_a_moment(held(&moved, READ | WRITE));
        remove(&moved);
        assert!(!moved.exists());
    }

    #[test]
    fn what_is_never_let_go_of_is_given_up_with_a_reason_for_the_user() {
        let file = new_file("held");
        let other_program = held(&file, READ);
        for e in [flush(&file).unwrap_err(), not_finished(rename(&file, &file.with_extension("mp4")).unwrap_err())] {
            assert!(e.to_string().starts_with("Another program has the new file open"), "{e:#}");
            // The log has what Windows said.
            assert_eq!(e.downcast_ref::<io::Error>().unwrap().raw_os_error(), Some(32));
        }
        remove(&file);
        assert!(file.exists());
        drop(other_program);
        remove(&file);
        assert!(!file.exists());
    }

    #[test]
    fn only_another_program_is_waited_for() {
        let tries_when = |code: i32| {
            let mut tries = 0;
            let failed = patiently(|| {
                tries += 1;
                Err::<(), _>(io::Error::from_raw_os_error(code))
            });
            assert_eq!(failed.unwrap_err().raw_os_error(), Some(code));
            tries
        };
        assert_eq!([5, 32, 33].map(tries_when), [5; 3]);
        // Not there, no such folder, drive full, drive gone.
        assert_eq!([2, 3, 112, 1167].map(tries_when), [1; 4]);

        let said = |code| not_finished(io::Error::from_raw_os_error(code)).to_string();
        assert_eq!((said(112), said(3)), (FULL.into(), GONE.into()));
        for code in [2, 5, 32, 112, 1167] {
            assert!(said(code).ends_with('.') && !said(code).contains(['\\', '\n']), "{}", said(code));
        }
    }
}
