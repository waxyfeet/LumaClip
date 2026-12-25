//! The files that jobs write: half-written ones, which never stay; a new file that takes the
//! place of a recording; and what is left when LumaClip was ended in the middle of it.

use lumaclip_core::lost::OwnFileName;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// What a recording is called while the file that replaces it is not confirmed yet.
const PARKED: &str = ".lumaclip-old";
/// Half-written files start with one of these, followed by 32 digits and letters.
const MAKING: [&str; 3] = [".making_", ".overwrite_", ".shrink_"];
/// How long a recording that another program has open is waited for, or our own FFmpeg that
/// makes one picture of it. What takes longer has ended by then (`leave_alone`).
const PATIENCE: Duration = Duration::from_secs(6);

/// The files that the jobs of this run are at work on. Clearing up leaves them alone.
static IN_HAND: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

fn in_hand<T>(look: impl FnOnce(&mut HashSet<PathBuf>) -> T) -> T {
    look(IN_HAND.lock().get_or_insert_with(HashSet::new))
}

/// Does `step`, again and again while another program has the file open. A virus scanner or
/// the search of Windows holds a new file for a moment.
fn patiently<T>(patience: Duration, cancel: &AtomicBool, step: impl Fn() -> std::io::Result<T>) -> std::io::Result<T> {
    let start = Instant::now();
    loop {
        match step() {
            Err(e) if is_in_use(&e) && start.elapsed() < patience && !cancel.load(Ordering::Relaxed) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            done => return done,
        }
    }
}

/// Access denied, or a sharing or lock violation.
fn is_in_use(e: &Error) -> bool {
    matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

/// Deletes a file of our own. One that will not go is in the log, and goes at the next start.
pub(crate) fn remove(path: &Path) {
    let never = AtomicBool::new(false);
    match patiently(Duration::from_secs(1), &never, || std::fs::remove_file(path)) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            tracing::warn!("'{}' could not be deleted yet: {e}", path.display());
        }
        _ => {}
    }
}

/// Gives a file of our own another name, in the place of what is called that already.
pub(crate) fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let never = AtomicBool::new(false);
    patiently(Duration::from_secs(2), &never, || std::fs::rename(from, to))
}

/// A file that is being made. It is gone together with this, whatever happens, a crash
/// included, unless it has got its place before.
pub(crate) struct Unfinished {
    path: PathBuf,
}

impl Unfinished {
    pub(crate) fn making(folder: &Path) -> Self {
        Self::new(folder, MAKING[0])
    }

    /// Beside the recording that it is going to replace.
    pub(crate) fn overwriting(recording: &Path) -> Self {
        Self::new(recording.parent().unwrap_or(Path::new("")), MAKING[1])
    }

    pub(crate) fn shrinking(recording: &Path) -> Self {
        Self::new(recording.parent().unwrap_or(Path::new("")), MAKING[2])
    }

    fn new(folder: &Path, start: &str) -> Self {
        let path = folder.join(format!("{start}{}.mp4", Uuid::new_v4().simple()));
        in_hand(|files| files.insert(path.clone()));
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Gives the finished file its name, or this name with a number when there is one
    /// already: nothing is ever written over.
    pub(crate) fn keep_as(self, folder: &Path, file_name: &str) -> std::io::Result<PathBuf> {
        let place = crate::state::unique_export_path(folder, file_name);
        rename(&self.path, &place)?;
        Ok(place)
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        // The names under which the export and the shrink write it, before it is checked.
        for ending in ["mp4", "tmp.mp4", "try1.mp4", "try2.mp4", "try3.mp4", "try4.mp4"] {
            remove(&self.path.with_extension(ending));
        }
        in_hand(|files| files.remove(&self.path));
    }
}

fn parked_name(recording: &Path) -> PathBuf {
    let mut name = recording.as_os_str().to_owned();
    name.push(PARKED);
    PathBuf::from(name)
}

/// A recording that has been moved aside for the file that takes its place. It goes back,
/// unless it is let go of.
struct Aside {
    recording: PathBuf,
    parked: PathBuf,
    /// The catalogue knows the new file: this one is no longer needed.
    is_replaced: bool,
}

impl Aside {
    fn park(recording: &Path, cancel: &AtomicBool) -> std::io::Result<Self> {
        let parked = parked_name(recording);
        if parked.exists() {
            // From an earlier time, and perhaps all there is of it.
            return Err(Error::new(ErrorKind::AlreadyExists, format!("'{}' is there already", parked.display())));
        }
        in_hand(|files| files.insert(parked.clone()));
        let aside = Self { recording: recording.to_path_buf(), parked, is_replaced: false };
        // An error drops `aside`, which finds nothing to bring back then.
        patiently(PATIENCE, cancel, || std::fs::rename(recording, &aside.parked))?;
        Ok(aside)
    }

    /// Deletes the old file. If that has to wait for a later start, the new one stays in its
    /// place all the same.
    fn let_go(mut self) {
        self.is_replaced = true;
        remove(&self.parked);
    }
}

impl Drop for Aside {
    fn drop(&mut self) {
        let never = AtomicBool::new(false);
        // Over the new file, when that is in its place by now.
        let back = patiently(PATIENCE, &never, || match !self.is_replaced && self.parked.exists() {
            true => std::fs::rename(&self.parked, &self.recording),
            false => Ok(()),
        });
        if let Err(e) = back {
            tracing::error!("'{}' could not be put back yet, the next start does it: {e}", self.parked.display());
        }
        in_hand(|files| files.remove(&self.parked));
    }
}

/// Why a recording was not replaced. It is as it was in every case.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum NotReplaced {
    Cancelled,
    /// For the user.
    Because(String),
}

/// Puts `new` in the place of `recording`. `confirm` makes it known to the catalogue; what
/// it gives is given back. The recording is there until then, under another name, and only
/// goes when all of it has worked; if anything does not, it is back in its place.
pub(crate) fn replace<T>(
    recording: &Path,
    new: Unfinished,
    cancel: &AtomicBool,
    confirm: impl FnOnce() -> Result<T, String>,
) -> Result<T, NotReplaced> {
    let because = |e: Error| {
        if cancel.load(Ordering::Relaxed) {
            return NotReplaced::Cancelled;
        }
        tracing::warn!("'{}' was not replaced: {e}", recording.display());
        let why = match e.kind() {
            _ if matches!(e.raw_os_error(), Some(32 | 33)) => {
                "This clip is being used right now. Close the program that has it open, and try again."
            }
            ErrorKind::PermissionDenied => {
                "Windows does not let LumaClip change this clip. Close the program that has it open, and look whether the file is write-protected."
            }
            ErrorKind::NotFound => "The video of this clip is not there any more.",
            ErrorKind::AlreadyExists => {
                "An earlier version of this clip still lies beside it, in a file that ends with .lumaclip-old. Quit LumaClip and start it again. If the file is still there then, move it to another folder."
            }
            _ => "Windows did not let LumaClip put the new file in its place. Try again.",
        };
        NotReplaced::Because(why.into())
    };
    let aside = Aside::park(recording, cancel).map_err(because)?;
    patiently(PATIENCE, cancel, || std::fs::rename(new.path(), recording)).map_err(because)?;
    // The last moment to stop: from here on the clip is the new one.
    if cancel.load(Ordering::Relaxed) {
        return Err(NotReplaced::Cancelled);
    }
    let confirmed = confirm().map_err(NotReplaced::Because)?;
    aside.let_go();
    Ok(confirmed)
}

/// What becomes of a recording that was still aside when LumaClip was ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Parked {
    GoesBack,
    Goes,
    /// Which of the two files is the right one cannot be told.
    Stays,
}

/// `known`: the size of the file that the catalogue has for this clip. `here`: that of the
/// one in its place.
fn settle(parked: u64, here: Option<u64>, known: Option<u64>) -> Parked {
    match (here, known) {
        (None, _) => Parked::GoesBack,
        (Some(here), Some(known)) if here == known && parked != known => Parked::Goes,
        // The new file never got as far as the catalogue.
        (Some(here), Some(known)) if parked == known && here != known => Parked::GoesBack,
        _ => Parked::Stays,
    }
}

/// Whether a job was writing the file called `name` and did not get to its end. Earlier
/// versions wrote "Hades_II_2026-03-14_20-11-05_123_1a2b3c4d_sdr.tmp.mp4".
fn is_half_written(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".mp4") else {
        return false;
    };
    match MAKING.iter().find_map(|start| stem.strip_prefix(start)?.split_at_checked(32)) {
        Some((id, rest)) => {
            let endings = ["", ".tmp", ".try1", ".try2", ".try3", ".try4"];
            id.bytes().all(|b| b.is_ascii_hexdigit()) && endings.contains(&rest)
        }
        None => stem.strip_suffix(".tmp").is_some_and(|stem| OwnFileName::read(stem).is_some()),
    }
}

/// After LumaClip was ended in the middle of a job (a crash, a power cut): brings back the
/// recordings that were aside, and deletes what was half-written. Only in `folders`, which
/// are the ones it writes to, and only what cannot be anything else. `known`: the size of
/// the file that the catalogue has at a place.
pub(crate) fn clear_up(folders: &HashSet<PathBuf>, known: &dyn Fn(&Path) -> Option<u64>) {
    for folder in folders {
        // One that is not there, or not connected, has nothing to clear up.
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        let files: Vec<PathBuf> = entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .map(|entry| entry.path())
            .collect();
        let named = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        for parked in files.iter().filter(|path| named(path).ends_with(&format!(".mp4{PARKED}"))) {
            bring_back(parked, known);
        }
        for path in files.iter().filter(|path| is_half_written(&named(path))) {
            let stem = path.with_extension("").with_extension("mp4");
            if !in_hand(|files| files.contains(path) || files.contains(&stem)) {
                tracing::info!("Clearing away '{}', which was never finished", path.display());
                remove(path);
            }
        }
    }
}

fn bring_back(parked: &Path, known: &dyn Fn(&Path) -> Option<u64>) {
    if in_hand(|files| files.contains(parked)) {
        return;
    }
    let recording = parked.with_extension("");
    let size = |path: &Path| std::fs::metadata(path).ok().map(|meta| meta.len());
    let Some(parked_size) = size(parked) else {
        return;
    };
    match settle(parked_size, size(&recording), known(&recording)) {
        Parked::Goes => remove(parked),
        Parked::GoesBack => match rename(parked, &recording) {
            Ok(()) => tracing::info!("'{}' is back: replacing it was not finished", recording.display()),
            Err(e) => tracing::warn!("'{}' could not be put back: {e}", parked.display()),
        },
        Parked::Stays => tracing::warn!("'{}' stays: which file is the right one is not clear", parked.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("lumaclip_jobs_{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, name: &str, content: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, content).unwrap();
            path
        }

        /// The files in it and what they hold, by name.
        fn holds(&self) -> Vec<(String, String)> {
            let mut files: Vec<_> = std::fs::read_dir(&self.0)
                .unwrap()
                .flatten()
                .map(|e| (e.file_name().to_string_lossy().into_owned(), std::fs::read_to_string(e.path()).unwrap()))
                .collect();
            files.sort();
            files
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn files(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected.iter().map(|(name, content)| (name.to_string(), content.to_string())).collect()
    }

    fn finished(recording: &Path, content: &str) -> Unfinished {
        let new = Unfinished::overwriting(recording);
        std::fs::write(new.path(), content).unwrap();
        new
    }

    static GO: AtomicBool = AtomicBool::new(false);

    #[test]
    fn a_half_written_file_goes_with_the_job_that_made_it() {
        let folder = Folder::new();
        let crashed = std::panic::catch_unwind(|| {
            let file = Unfinished::making(&folder.0);
            for ending in ["mp4", "tmp.mp4", "try3.mp4"] {
                std::fs::write(file.path().with_extension(ending), "half").unwrap();
            }
            panic!("the test wants this");
        });
        assert!(crashed.is_err());
        assert!(folder.holds().is_empty());
    }

    #[test]
    fn a_finished_file_gets_a_name_that_is_free() {
        let folder = Folder::new();
        folder.write("Boss.mp4", "the first");
        let file = Unfinished::making(&folder.0);
        std::fs::write(file.path(), "the second").unwrap();
        assert_eq!(file.keep_as(&folder.0, "Boss.mp4").unwrap(), folder.0.join("Boss (2).mp4"));
        assert_eq!(folder.holds(), files(&[("Boss (2).mp4", "the second"), ("Boss.mp4", "the first")]));
    }

    #[test]
    fn a_recording_goes_only_when_the_catalogue_knows_the_new_file() {
        let folder = Folder::new();
        let clip = folder.write("clip.mp4", "old");
        let at_that_moment = || {
            assert_eq!(folder.holds(), files(&[("clip.mp4", "new"), ("clip.mp4.lumaclip-old", "old")]));
            Ok(())
        };
        assert_eq!(replace(&clip, finished(&clip, "new"), &GO, at_that_moment), Ok(()));
        assert_eq!(folder.holds(), files(&[("clip.mp4", "new")]));

        let refused = replace::<()>(&clip, finished(&clip, "newer"), &GO, || Err("the catalogue is locked".into()));
        assert_eq!(refused, Err(NotReplaced::Because("the catalogue is locked".into())));
        assert_eq!(folder.holds(), files(&[("clip.mp4", "new")]));
    }

    #[test]
    fn a_crash_while_replacing_brings_the_recording_back() {
        let folder = Folder::new();
        let clip = folder.write("clip.mp4", "old");
        let crashed = std::panic::catch_unwind(|| {
            let _ = replace::<()>(&clip, finished(&clip, "new"), &GO, || panic!("the test wants this"));
        });
        assert!(crashed.is_err());
        assert_eq!(folder.holds(), files(&[("clip.mp4", "old")]));
    }

    /// The way FFmpeg opens a file: others may read and write, but not move it.
    fn open_as_ffmpeg_does(path: &Path) -> std::fs::File {
        std::fs::OpenOptions::new().read(true).share_mode(1 | 2).open(path).unwrap()
    }

    #[test]
    fn a_recording_that_is_in_use_is_waited_for() {
        let folder = Folder::new();
        let clip = folder.write("clip.mp4", "old");
        let reader = open_as_ffmpeg_does(&clip);
        let later = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(700));
            drop(reader);
        });
        assert_eq!(replace(&clip, finished(&clip, "new"), &GO, || Ok(())), Ok(()));
        later.join().unwrap();
        assert_eq!(folder.holds(), files(&[("clip.mp4", "new")]));
    }

    #[test]
    fn a_recording_that_stays_in_use_is_left_alone_and_that_is_said() {
        let folder = Folder::new();
        let clip = folder.write("clip.mp4", "old");
        let reader = open_as_ffmpeg_does(&clip);
        let start = Instant::now();
        let refused = replace::<()>(&clip, finished(&clip, "new"), &GO, || panic!("nothing was replaced"));
        assert!(start.elapsed() >= PATIENCE);
        let Err(NotReplaced::Because(why)) = refused else { panic!("{refused:?}") };
        assert!(why.contains("Close the program that has it open"));

        // The user does not have to wait for that.
        let (start, stop) = (Instant::now(), AtomicBool::new(false));
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                stop.store(true, Ordering::Relaxed);
            });
            assert_eq!(replace(&clip, finished(&clip, "new"), &stop, || Ok(())), Err(NotReplaced::Cancelled));
        });
        assert!(start.elapsed() < Duration::from_secs(1));
        drop(reader);
        assert_eq!(folder.holds(), files(&[("clip.mp4", "old")]));
    }

    #[test]
    fn a_player_that_lets_others_move_the_file_is_no_hindrance() {
        let folder = Folder::new();
        let clip = folder.write("clip.mp4", "old");
        // As LumaClip's own window plays it.
        let playing = std::fs::File::open(&clip).unwrap();
        assert_eq!(replace(&clip, finished(&clip, "new"), &GO, || Ok(())), Ok(()));
        assert_eq!(std::io::read_to_string(playing).unwrap(), "old");
        assert_eq!(folder.holds(), files(&[("clip.mp4", "new")]));
    }

    #[test]
    fn an_old_file_that_will_not_go_does_not_come_back_over_the_new_one() {
        let folder = Folder::new();
        let clip = folder.write("clip.mp4", "the old one");
        let mut scanner = None;
        let look_at_it = || {
            scanner = Some(open_as_ffmpeg_does(&parked_name(&clip)));
            Ok(())
        };
        assert_eq!(replace(&clip, finished(&clip, "new"), &GO, look_at_it), Ok(()));
        assert_eq!(folder.holds(), files(&[("clip.mp4", "new"), ("clip.mp4.lumaclip-old", "the old one")]));
        drop(scanner);
        clear_up(&HashSet::from([folder.0.clone()]), &|_| Some("new".len() as u64));
        assert_eq!(folder.holds(), files(&[("clip.mp4", "new")]));
    }

    #[test]
    fn a_recording_comes_back_also_when_something_looks_at_the_files_right_then() {
        let folder = Folder::new();
        let parked = folder.write("clip.mp4.lumaclip-old", "old");
        let half = folder.write("clip.mp4", "a new one");
        let scanners = [open_as_ffmpeg_does(&parked), open_as_ffmpeg_does(&half)];
        let later = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(scanners);
        });
        clear_up(&HashSet::from([folder.0.clone()]), &|_| Some("old".len() as u64));
        later.join().unwrap();
        assert_eq!(folder.holds(), files(&[("clip.mp4", "old")]));
    }

    #[test]
    fn which_of_two_files_stays_is_decided_by_the_catalogue() {
        assert_eq!(settle(900, None, Some(900)), Parked::GoesBack);
        assert_eq!(settle(900, None, None), Parked::GoesBack);
        assert_eq!(settle(900, Some(500), Some(500)), Parked::Goes);
        assert_eq!(settle(900, Some(500), Some(900)), Parked::GoesBack);
        assert_eq!(settle(900, Some(500), Some(700)), Parked::Stays);
        assert_eq!(settle(900, Some(500), None), Parked::Stays);
        assert_eq!(settle(900, Some(900), Some(900)), Parked::Stays);
    }

    #[test]
    fn only_our_own_half_written_files_are_known_as_such() {
        let id = "0123456789abcdef0123456789abcdef";
        for ours in [
            format!(".making_{id}.mp4"),
            format!(".making_{id}.tmp.mp4"),
            format!(".overwrite_{id}.mp4"),
            format!(".overwrite_{id}.tmp.mp4"),
            format!(".shrink_{id}.try4.mp4"),
            "Hades_II_2026-03-14_20-11-05_123_1a2b3c4d_trim_5e6f7a8b.tmp.mp4".into(),
            "Hades_II_2026-03-14_20-11-05_123_1a2b3c4d_discord_20mb.tmp.mp4".into(),
        ] {
            assert!(is_half_written(&ours), "{ours}");
        }
        for not_ours in [
            "holiday.tmp.mp4".into(),
            "Hades_II_2026-03-14_20-11-05_123_1a2b3c4d.mp4".into(),
            "Hades_II_2026-03-14_20-11-05_123_1a2b3c4d.mp4.lumaclip-tmp".into(),
            ".making_.mp4".into(),
            format!(".making_{id}0.mp4"),
            format!(".making_{id}.mkv"),
            format!(".making_{id}.try5.mp4"),
            format!(".making_{}.mp4", id.replace('a', "z")),
            format!("making_{id}.mp4"),
            format!(".other_{id}.mp4"),
        ] {
            assert!(!is_half_written(&not_ours), "{not_ours}");
        }
    }

    #[test]
    fn the_next_start_clears_up_and_leaves_everything_else() {
        let folder = Folder::new();
        let id = "0123456789abcdef0123456789abcdef";
        folder.write(&format!(".overwrite_{id}.mp4"), "half");
        folder.write("holiday.tmp.mp4", "the user's");
        folder.write("a.mp4.lumaclip-old", "aside");
        folder.write("b.mp4.lumaclip-old", "old one");
        folder.write("b.mp4", "new");
        folder.write("c.mp4.lumaclip-old", "aside");
        folder.write("c.mp4", "nobody knows it");
        folder.write("clip.mp4", "a clip");
        // Something that a job of this run is writing at the same time.
        let running = Unfinished::making(&folder.0);
        std::fs::write(running.path().with_extension("tmp.mp4"), "under way").unwrap();

        let known = |path: &Path| match path.file_name().unwrap().to_str().unwrap() {
            "b.mp4" => Some("new".len() as u64),
            "a.mp4" | "c.mp4" => Some("aside".len() as u64),
            other => panic!("{other}"),
        };
        clear_up(&HashSet::from([folder.0.clone(), folder.0.join("not there")]), &known);
        let left = folder.holds();
        assert!(left[0].0.starts_with(".making_") && left[0].1 == "under way");
        assert_eq!(
            left[1..],
            files(&[
                ("a.mp4", "aside"),
                ("b.mp4", "new"),
                ("c.mp4", "aside"),
                ("clip.mp4", "a clip"),
                ("holiday.tmp.mp4", "the user's"),
            ])
        );
    }
}
