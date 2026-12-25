//! Gets a running LumaClip and its exports out of the way before files are replaced or removed.

use crate::computer::{Computer, Running};
use crate::files::is_in_use;
use crate::folders::paths_refer_same_file;
use crate::*;
use std::time::Duration;

const LUMACLIP_EXES: [&str; 3] = [APP_EXE_NAME, LEGACY_STUDIO_EXE_NAME, LEGACY_DAEMON_EXE_NAME];
const FFMPEG_EXES: [&str; 2] = [FFMPEG_EXE_NAME, FFPROBE_EXE_NAME];

const STEP: Duration = Duration::from_millis(100);
/// FFmpeg that has been running for longer than this is an export. A thumbnail or a preview is
/// done sooner.
const SHORT_WORK: Duration = Duration::from_secs(3);
/// LumaClip may have more exports in a row, with a moment between them.
const BETWEEN_EXPORTS: Duration = Duration::from_secs(2);
/// Exports that were stopped are over when nothing has come after them for this long. LumaClip
/// tries some of them again, and it deletes the unfinished files in this time.
const STAYED_AWAY: Duration = Duration::from_secs(1);
/// Setup goes on after this long even if LumaClip still starts new ones. It is asked to quit
/// next.
const ENOUGH_STOPPING: Duration = Duration::from_secs(15);
/// A LumaClip that was asked to quit is usually gone by then. After that the user is asked.
const QUICK_QUIT: Duration = Duration::from_secs(5);
/// How long a silent run, which has nobody to ask, waits for an export or for a save.
const SILENT_PATIENCE: Duration = Duration::from_secs(5 * 60);

/// Shows what setup is doing and answers when something is in its way.
pub(crate) trait Front {
    fn progress(&mut self, percent: u32, text: &str);
    /// Asked ten times a second for as long as it goes on.
    fn busy(&mut self, what: Busy, waited: Duration) -> Answer;
    /// Says when the old files begin to go out, and when the new ones are in or the old ones are
    /// back. Setup must not be cut off between the two.
    fn swapping(&mut self, _now: bool) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Busy {
    /// An export or a post is waiting or running, which ends with LumaClip.
    Exporting,
    /// LumaClip was asked to quit and is still writing a recording or a clip.
    Saving,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answer {
    Wait,
    StopIt,
    Cancel,
}

/// Setup was called off while it waited, with nothing changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CalledOff(pub(crate) Busy);

impl std::fmt::Display for CalledOff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.0 {
            Busy::Exporting => "Nothing was changed. LumaClip is still making copies or posting: try again when that is done.",
            Busy::Saving => "Nothing was changed. LumaClip is still saving and then closes: try again after that.",
        })
    }
}

impl std::error::Error for CalledOff {}

/// Nobody is there to answer: waits for a few minutes, then leaves everything as it is.
pub(crate) struct Silent;

impl Front for Silent {
    fn progress(&mut self, _percent: u32, _text: &str) {}

    fn busy(&mut self, _what: Busy, waited: Duration) -> Answer {
        if waited < SILENT_PATIENCE {
            Answer::Wait
        } else {
            Answer::Cancel
        }
    }
}

/// Ends what runs from `folders`, once its exports and saves are done, so that the files there
/// can be replaced. `closed` is set to the LumaClip that was closed for it, which has to be
/// started again if the files stay as they are.
///
/// With `any_lumaclip` a LumaClip from another folder is asked to quit too: only one runs at a
/// time, and the one just installed is going to be started. It is asked, never forced.
pub(crate) fn make_way(
    computer: &dyn Computer,
    folders: &[PathBuf],
    any_lumaclip: bool,
    front: &mut dyn Front,
    closed: &mut Option<PathBuf>,
) -> Result<()> {
    // Exports first: they end when their LumaClip quits.
    let stopped = wait_for_exports(computer, folders, any_lumaclip, front)?;
    quit_lumaclip(computer, folders, any_lumaclip, front, closed)?;
    // LumaClip up to 1.2.1 leaves an export running when it quits.
    if stopped {
        return stop_exports(computer, folders, false);
    }
    wait_for_exports(computer, folders, false, front).map(|_| ())
}

/// What LumaClip is still working on.
struct Work {
    /// Exports, but also thumbnails and previews.
    ffmpeg: Vec<Running>,
    /// Exports and posts that are waiting or running, as LumaClip itself counts them.
    jobs: usize,
}

/// Looks at what the LumaClip in `folders` is working on, or at any LumaClip.
///
/// An FFmpeg belongs to the LumaClip that started it, wherever its file is: the settings can
/// name one that the user has. One that runs from `folders` counts without its LumaClip too.
fn work_of(computer: &dyn Computer, folders: &[PathBuf], any_lumaclip: bool) -> Result<Work> {
    let running = computer.running(&[LUMACLIP_EXES.as_slice(), &FFMPEG_EXES].concat())?;
    let (mut lumaclips, mut ffmpeg): (Vec<Running>, Vec<Running>) = running
        .into_iter()
        .partition(|p| LUMACLIP_EXES.iter().any(|name| name.eq_ignore_ascii_case(&p.name)));
    lumaclips.retain(|p| any_lumaclip || runs_from(p, folders));
    ffmpeg.retain(|p| runs_from(p, folders) || lumaclips.iter().any(|l| has_started(l, p)));
    let jobs = computer.unfinished_jobs(&|pid| lumaclips.iter().any(|l| l.pid == pid));
    Ok(Work { ffmpeg, jobs })
}

/// The number of a program that has ended is given to a new one some time. So the older one of
/// the two has to be the one that started the other.
fn has_started(lumaclip: &Running, program: &Running) -> bool {
    program.parent == lumaclip.pid && lumaclip.age >= program.age
}

/// Returns true if the user did not want to wait and had them stopped.
fn wait_for_exports(
    computer: &dyn Computer,
    folders: &[PathBuf],
    any_lumaclip: bool,
    front: &mut dyn Front,
) -> Result<bool> {
    let mut waited = Duration::ZERO;
    let mut last_export = None;
    loop {
        let Work { ffmpeg, jobs } = work_of(computer, folders, any_lumaclip)?;
        let nothing = ffmpeg.is_empty() && jobs == 0;
        if jobs > 0 || ffmpeg.iter().any(|p| p.age >= SHORT_WORK) {
            last_export = Some(waited);
        }
        match last_export {
            None if nothing || waited >= SHORT_WORK => return Ok(false),
            Some(at) if nothing && waited - at >= BETWEEN_EXPORTS => return Ok(false),
            None => {}
            Some(_) => match front.busy(Busy::Exporting, waited) {
                Answer::Wait => {}
                Answer::StopIt => {
                    // A LumaClip that counts its jobs also ends them when it quits, the ones
                    // that are waiting too. One by one, each would only make room for the next.
                    if jobs == 0 {
                        stop_exports(computer, folders, any_lumaclip)?;
                    }
                    return Ok(true);
                }
                Answer::Cancel => return Err(CalledOff(Busy::Exporting).into()),
            },
        }
        computer.wait(STEP);
        waited += STEP;
    }
}

/// Ends every export, and every FFmpeg that LumaClip starts after it, until none comes any more.
///
/// LumaClip is still running meanwhile, and for 1.0 to 1.2.1 that is the safe order. An FFmpeg
/// that setup ends reports an error (`ENDED_BY_SETUP` in running.rs), and those versions go by
/// that: they delete the unfinished file and leave the export there. Where the graphics card
/// was converting HDR they first try once more on the processor, which is ended here as well,
/// with the same outcome. Only after an FFmpeg without an error do they replace the clip or
/// delete the original, so a half-written file never gets that far.
///
/// With LumaClip closed first, its unfinished files would stay behind, and it could be cut off
/// between replacing a clip and noting that in its catalogue.
fn stop_exports(computer: &dyn Computer, folders: &[PathBuf], any_lumaclip: bool) -> Result<()> {
    let (mut waited, mut quiet) = (Duration::ZERO, Duration::ZERO);
    while quiet < STAYED_AWAY && waited < ENOUGH_STOPPING {
        let ffmpeg = work_of(computer, folders, any_lumaclip)?.ffmpeg;
        ffmpeg.iter().for_each(|p| computer.end(p));
        quiet = if ffmpeg.is_empty() { quiet + STEP } else { Duration::ZERO };
        computer.wait(STEP);
        waited += STEP;
    }
    Ok(())
}

fn quit_lumaclip(
    computer: &dyn Computer,
    folders: &[PathBuf],
    any_lumaclip: bool,
    front: &mut dyn Front,
    closed: &mut Option<PathBuf>,
) -> Result<()> {
    let at_first = computer.running(&LUMACLIP_EXES)?;
    let concerned = |p: &Running| any_lumaclip || runs_from(p, folders);
    if !at_first.iter().any(concerned) {
        return Ok(());
    }
    let from_here = || -> Result<Vec<Running>> {
        let mut running = computer.running(&LUMACLIP_EXES)?;
        running.retain(|p| runs_from(p, folders));
        Ok(running)
    };

    // Ending the process cuts off a save that is being written, and leaves a recording in
    // progress to be recovered at the next start. A LumaClip that can be asked to quit is
    // asked and waited for. Only that one: a LumaClip in another user's session cannot be
    // asked.
    let may_ask = |pid: u32| at_first.iter().any(|p| p.pid == pid && concerned(p));
    if let Some(asked) = computer.ask_to_quit(&may_ask) {
        front.progress(70, "Waiting for LumaClip to finish saving and close...");
        let mut waited = Duration::ZERO;
        while computer.running(&LUMACLIP_EXES)?.iter().any(|p| p.pid == asked) {
            if waited >= QUICK_QUIT {
                match front.busy(Busy::Saving, waited) {
                    Answer::Wait => {}
                    Answer::StopIt => break,
                    Answer::Cancel => return Err(CalledOff(Busy::Saving).into()),
                }
            }
            computer.wait(STEP);
            waited += STEP;
        }
    }

    // One that does not understand the request (up to 0.2), or that is to stop now: its
    // windows are closed, and what is left after a moment is ended.
    let left = from_here()?;
    if !left.is_empty() {
        computer.close_windows(&left);
        wait_until_none(&from_here, computer, Duration::from_millis(900))?;
        from_here()?.iter().for_each(|p| computer.end(p));
        wait_until_none(&from_here, computer, Duration::from_secs(2))?;
    }

    let now = computer.running(&LUMACLIP_EXES)?;
    *closed = at_first
        .iter()
        .filter(|p| !now.iter().any(|n| n.pid == p.pid))
        .find_map(|p| p.path.clone());
    if !from_here()?.is_empty() {
        bail!(
            "LumaClip is still running and could not be closed. Please quit LumaClip (right-click its icon next to the clock) and try again."
        );
    }
    Ok(())
}

fn wait_until_none(
    running: &dyn Fn() -> Result<Vec<Running>>,
    computer: &dyn Computer,
    at_most: Duration,
) -> Result<()> {
    let mut waited = Duration::ZERO;
    while waited < at_most && !running()?.is_empty() {
        computer.wait(STEP);
        waited += STEP;
    }
    Ok(())
}

/// Whether a program runs from one of these folders. When Windows does not say where its file
/// is, the file of that name in the folder being in use tells it.
fn runs_from(program: &Running, folders: &[PathBuf]) -> bool {
    folders.iter().any(|folder| match &program.path {
        Some(path) => path.parent().is_some_and(|dir| paths_refer_same_file(dir, folder)),
        None => is_in_use(&folder.join(&program.name)),
    })
}
