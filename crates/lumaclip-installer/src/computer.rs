//! What setup and uninstaller do on this computer outside LumaClip's own folder. It is behind
//! a trait so that the tests can put a stand-in in its place: no test ends a program or writes
//! to the registry.

use crate::registration::{self, UninstallEntry};
use crate::*;
use crate::{running, uninstall};
use std::time::Duration;

/// A program that is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Running {
    pub(crate) pid: u32,
    /// File name of the program.
    pub(crate) name: String,
    /// The file it runs from. `None` when Windows does not say, because it has more rights
    /// than setup or belongs to another user.
    pub(crate) path: Option<PathBuf>,
    /// The number of the program that started it, which may be gone by now.
    pub(crate) parent: u32,
    /// How long it has been running.
    pub(crate) age: Duration,
}

pub(crate) trait Computer {
    /// The programs with one of these file names, without this one.
    fn running(&self, names: &[&str]) -> Result<Vec<Running>>;
    /// Asks the LumaClip of this session to quit, as "Quit" in its tray menu does, if it
    /// understands the request and `may_ask` allows its process. Returns that process.
    fn ask_to_quit(&self, may_ask: &dyn Fn(u32) -> bool) -> Option<u32>;
    /// How many exports and posts are waiting or running in the LumaClip of this session, if
    /// `may_ask` allows its process. One up to 1.2.1 does not tell, which counts as none.
    fn unfinished_jobs(&self, may_ask: &dyn Fn(u32) -> bool) -> usize;
    fn close_windows(&self, programs: &[Running]);
    fn end(&self, program: &Running);
    fn wait(&self, time: Duration);
    fn start(&self, exe: &Path, args: &[&str]) -> Result<()>;
    /// Deletes a file that is still in use as soon as it is free, then the folder if one is
    /// given and it is empty.
    fn remove_when_free(&self, file: &Path, then_folder: Option<&Path>);

    /// Where LumaClip is, according to its entry in Settings > Apps.
    fn registered_dir(&self) -> Option<PathBuf>;
    fn register(&self, entry: &UninstallEntry) -> Result<()>;
    fn unregister(&self) -> Result<()>;
    /// What starts with Windows under a name that LumaClip uses: the name and the command.
    fn autostart(&self) -> Vec<(&'static str, String)>;
    /// Lets this program start with Windows, or none under LumaClip's names.
    fn set_autostart(&self, app_exe: Option<&Path>) -> Result<()>;
    fn remove_autostart(&self, name: &str) -> Result<()>;
}

/// The computer setup runs on.
pub(crate) struct ThisComputer;

impl Computer for ThisComputer {
    fn running(&self, names: &[&str]) -> Result<Vec<Running>> {
        running::find_running(names)
    }

    fn ask_to_quit(&self, may_ask: &dyn Fn(u32) -> bool) -> Option<u32> {
        running::request_graceful_quit(TRAY_WINDOW_CLASS, may_ask)
    }

    fn unfinished_jobs(&self, may_ask: &dyn Fn(u32) -> bool) -> usize {
        running::unfinished_jobs(TRAY_WINDOW_CLASS, may_ask)
    }

    fn close_windows(&self, programs: &[Running]) {
        running::close_windows(programs);
    }

    fn end(&self, program: &Running) {
        running::end(program);
    }

    fn wait(&self, time: Duration) {
        std::thread::sleep(time);
    }

    fn start(&self, exe: &Path, args: &[&str]) -> Result<()> {
        running::start(exe, args)
    }

    fn remove_when_free(&self, file: &Path, then_folder: Option<&Path>) {
        // It keeps running until the user clicks Finish. Retry once a second for ten minutes.
        const TRIES: u32 = 600;
        let _ = uninstall::self_delete_helper(file, then_folder, TRIES).spawn();
    }

    fn registered_dir(&self) -> Option<PathBuf> {
        registration::read_uninstall_install_location()
    }

    fn register(&self, entry: &UninstallEntry) -> Result<()> {
        registration::write_uninstall_registry(entry)
    }

    fn unregister(&self) -> Result<()> {
        registration::delete_uninstall_registry()
    }

    fn autostart(&self) -> Vec<(&'static str, String)> {
        registration::read_autostart()
    }

    fn set_autostart(&self, app_exe: Option<&Path>) -> Result<()> {
        registration::set_autostart_registry(app_exe)
    }

    fn remove_autostart(&self, name: &str) -> Result<()> {
        registration::remove_autostart(name)
    }
}
