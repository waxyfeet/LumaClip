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
/// A LumaClip that was asked to quit is usually gone by then. After that the user is asked.
const QUICK_QUIT: Duration = Duration::from_secs(5);
/// How long a silent run, which has nobody to ask, waits for an export or for a save.
const SILENT_PATIENCE: Duration = Duration::from_secs(5 * 60);

/// Shows what setup is doing and answers when something is in its way.
pub(crate) trait Front {
    fn progress(&mut self, percent: u32, text: &str);
    /// Asked ten times a second for as long as it goes on.
    fn busy(&mut self, what: Busy, waited: Duration) -> Answer;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Busy {
    /// An export is running, which ends with LumaClip.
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
            Busy::Exporting => "Nothing was changed. LumaClip is exporting: try again when that is done.",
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
    let mut with_exports = folders.to_vec();
    if any_lumaclip {
        let running = computer.running(&LUMACLIP_EXES)?;
        with_exports.extend(running.iter().filter_map(|p| Some(p.path.as_ref()?.parent()?.into())));
    }
    wait_for_exports(computer, &with_exports, front)?;
    quit_lumaclip(computer, folders, any_lumaclip, front, closed)?;
    // LumaClip up to 1.2.1 leaves an export running when it quits.
    wait_for_exports(computer, folders, front)
}

fn wait_for_exports(
    computer: &dyn Computer,
    folders: &[PathBuf],
    front: &mut dyn Front,
) -> Result<()> {
    let mut waited = Duration::ZERO;
    let mut last_export = None;
    loop {
        let mut ffmpeg = computer.running(&FFMPEG_EXES)?;
        ffmpeg.retain(|p| runs_from(p, folders));
        if ffmpeg.iter().any(|p| p.age >= SHORT_WORK) {
            last_export = Some(waited);
        }
        match last_export {
            None if ffmpeg.is_empty() || waited >= SHORT_WORK => return Ok(()),
            Some(at) if ffmpeg.is_empty() && waited - at >= BETWEEN_EXPORTS => return Ok(()),
            None => {}
            Some(_) => match front.busy(Busy::Exporting, waited) {
                Answer::Wait => {}
                Answer::StopIt => {
                    ffmpeg.iter().for_each(|p| computer.end(p));
                    computer.wait(Duration::from_secs(1)); // LumaClip removes the unfinished file
                    return Ok(());
                }
                Answer::Cancel => return Err(CalledOff(Busy::Exporting).into()),
            },
        }
        computer.wait(STEP);
        waited += STEP;
    }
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
