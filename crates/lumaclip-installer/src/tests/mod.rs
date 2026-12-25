//! No test touches the real computer. Every folder is below the temp folder, and the programs
//! that run, the registry and the passing of time are a stand-in.

mod bundle;
mod choices;
mod install;
mod running;
mod uninstall;

use crate::bundle::BUNDLE_TRAILER_MAGIC;
use crate::computer::{Computer, Running};
use crate::folders::UserFolders;
use crate::install::{perform_install, InstallConfig};
use crate::make_way::{Answer, Busy, Front};
use crate::registration::{autostart_command_line, UninstallEntry, RUN_VALUE_NAME};
use crate::uninstall::perform_uninstall;
use crate::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::time::Duration;

/// A folder for one test, gone at its end.
struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        // Windows' shortcuts tell the long name of a folder. The one for temporary files is
        // often known by its short one.
        let temp = fs::canonicalize(std::env::temp_dir()).unwrap();
        let temp = PathBuf::from(temp.to_string_lossy().trim_start_matches(r"\\?\"));
        let dir = temp.join(format!("lumaclip_setup_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn join(&self, below: &str) -> PathBuf {
        self.0.join(below)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(path: PathBuf, content: impl AsRef<[u8]>) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, content).unwrap();
    path
}

/// Every file below a folder with what is in it.
fn files_below(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn collect(dir: &Path, prefix: &str, files: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if entry.path().is_dir() {
                files.insert(format!("{name}\\"), Vec::new());
                collect(&entry.path(), &format!("{name}\\"), files);
            } else {
                files.insert(name, fs::read(entry.path()).unwrap());
            }
        }
    }
    let mut files = BTreeMap::new();
    collect(dir, "", &mut files);
    files
}

fn names_in(dir: &Path) -> Vec<String> {
    files_below(dir).into_keys().collect()
}

/// Something that passes for a program file, told apart by `version`. The shell makes no
/// shortcut to a file that only begins like one.
fn program(version: &str) -> Vec<u8> {
    let mut file = program_header();
    file.extend(format!(" {version}").repeat(300).bytes());
    file
}

/// The beginning of a real program file: enough for finding where its signature is noted.
fn program_header() -> Vec<u8> {
    const PE: usize = 0x80;
    let mut header = vec![0u8; 0x200];
    header[..2].copy_from_slice(b"MZ");
    header[0x3C] = PE as u8;
    header[PE..PE + 4].copy_from_slice(b"PE\0\0");
    header[PE + 24..PE + 26].copy_from_slice(&[0x0B, 0x02]);
    header
}

/// Writes a setup like `scripts/build-release.ps1` does: the program, a ZIP and the trailer.
fn write_setup(path: &Path, files: &[(&str, Vec<u8>)]) {
    use flate2::{write::DeflateEncoder, Compression};
    let mut zip = Vec::new();
    let mut directory = Vec::new();
    for (name, plain) in files {
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(plain).unwrap();
        let packed = encoder.finish().unwrap();
        // What the header in front of a file and its line in the directory have in common.
        let mut common = Vec::new();
        for number in [20u16, 0, 8, 0, 0] {
            common.extend(number.to_le_bytes()); // version, flags, method (deflate), time, date
        }
        common.extend(crc32fast::hash(plain).to_le_bytes());
        common.extend((packed.len() as u32).to_le_bytes());
        common.extend((plain.len() as u32).to_le_bytes());
        common.extend((name.len() as u16).to_le_bytes());
        common.extend(0u16.to_le_bytes());

        let at = zip.len() as u32;
        zip.extend(b"PK\x03\x04");
        zip.extend(&common);
        zip.extend(name.as_bytes());
        zip.extend(&packed);

        directory.extend(b"PK\x01\x02");
        directory.extend(20u16.to_le_bytes());
        directory.extend(&common);
        directory.extend([0; 10]); // comment, disk, attributes
        directory.extend(at.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let directory_at = zip.len() as u32;
    zip.extend(&directory);
    zip.extend(b"PK\x05\x06");
    zip.extend([0; 4]);
    zip.extend((files.len() as u16).to_le_bytes());
    zip.extend((files.len() as u16).to_le_bytes());
    zip.extend((directory.len() as u32).to_le_bytes());
    zip.extend(directory_at.to_le_bytes());
    zip.extend([0; 2]);

    let mut setup = program_header();
    let zip_at = setup.len() as u64;
    setup.extend(&zip);
    setup.extend(zip_at.to_le_bytes());
    setup.extend((zip.len() as u64).to_le_bytes());
    setup.extend(BUNDLE_TRAILER_MAGIC);
    write(path.to_path_buf(), setup);
}

#[derive(Clone)]
struct Program {
    is: Running,
    started_at: Duration,
    /// How long it takes to quit when it is asked to. `None`: it does not understand that.
    quits_after: Option<Duration>,
    /// Closing its windows, or ending it, works.
    can_be_closed: bool,
    gone_at: Option<Duration>,
    /// How often the LumaClip that started it starts it again when it was ended.
    tries_left: u32,
}

#[derive(Default)]
struct StandIn {
    programs: RefCell<Vec<Program>>,
    /// The exports and posts that a LumaClip has: its number, and when each is done.
    jobs: RefCell<Vec<(u32, Duration)>>,
    registered: RefCell<Option<PathBuf>>,
    autostart: RefCell<Vec<(&'static str, String)>>,
    autostart_is_protected: Cell<bool>,
    registering_fails: Cell<bool>,
    starting_fails: Cell<bool>,
    /// What was done to programs and with programs, in this order.
    done: RefCell<Vec<String>>,
    clock: Cell<Duration>,
}

impl StandIn {
    /// Lets a program run from a file and returns its number. It neither quits nor closes.
    fn run(&self, path: Option<&Path>, name: &str) -> u32 {
        let mut programs = self.programs.borrow_mut();
        let pid = 100 + programs.len() as u32;
        programs.push(Program {
            is: Running {
                pid,
                name: name.into(),
                path: path.map(Into::into),
                parent: 0,
                age: Duration::ZERO,
            },
            started_at: Duration::ZERO,
            quits_after: None,
            can_be_closed: false,
            gone_at: None,
            tries_left: 0,
        });
        pid
    }

    fn change(&self, pid: u32, change: impl FnOnce(&mut Program)) {
        change(self.programs.borrow_mut().iter_mut().find(|p| p.is.pid == pid).unwrap());
    }

    /// The LumaClip in `dir`, as it is today: it quits when it is asked to.
    fn run_lumaclip(&self, dir: &Path) -> u32 {
        let pid = self.run(Some(&dir.join(APP_EXE_NAME)), APP_EXE_NAME);
        self.change(pid, |p| {
            p.is.age = Duration::from_secs(3600);
            p.quits_after = Some(Duration::from_millis(300));
            p.can_be_closed = true;
        });
        pid
    }

    /// An export that has been going on for a minute and needs `rest` more.
    fn run_export(&self, dir: &Path, rest: Duration) -> u32 {
        let pid = self.run(Some(&dir.join(FFMPEG_EXE_NAME)), FFMPEG_EXE_NAME);
        self.change(pid, |p| {
            p.is.age = Duration::from_secs(60);
            p.can_be_closed = true;
            p.gone_at = Some(rest);
        });
        pid
    }

    fn is_running(&self, pid: u32) -> bool {
        let now = self.clock.get();
        self.programs.borrow().iter().any(|p| p.is.pid == pid && p.runs_at(now))
    }

    fn done(&self) -> Vec<String> {
        self.done.borrow().clone()
    }

    fn note(&self, text: String) {
        self.done.borrow_mut().push(text);
    }
}

impl Program {
    fn runs_at(&self, time: Duration) -> bool {
        self.started_at <= time && self.gone_at.is_none_or(|gone| gone > time)
    }
}

impl Computer for StandIn {
    fn running(&self, names: &[&str]) -> Result<Vec<Running>> {
        let now = self.clock.get();
        let programs = self.programs.borrow();
        Ok(programs
            .iter()
            .filter(|p| p.runs_at(now) && names.iter().any(|n| n.eq_ignore_ascii_case(&p.is.name)))
            .map(|p| Running { age: p.is.age + now - p.started_at, ..p.is.clone() })
            .collect())
    }

    fn ask_to_quit(&self, may_ask: &dyn Fn(u32) -> bool) -> Option<u32> {
        let now = self.clock.get();
        let mut programs = self.programs.borrow_mut();
        let asked = programs.iter_mut().find(|p| p.quits_after.is_some() && may_ask(p.is.pid))?;
        let (pid, gone_at) = (asked.is.pid, now + asked.quits_after?);
        asked.gone_at = Some(gone_at);
        self.note(format!("asked {pid}"));
        // One that counts its jobs also ends them. Up to 1.2.1 an export goes on.
        if self.jobs.borrow().iter().any(|&(of, _)| of == pid) {
            programs.iter_mut().filter(|p| p.is.parent == pid).for_each(|p| p.gone_at = Some(gone_at));
        }
        Some(pid)
    }

    fn unfinished_jobs(&self, may_ask: &dyn Fn(u32) -> bool) -> usize {
        let now = self.clock.get();
        let jobs = self.jobs.borrow();
        jobs.iter().filter(|&&(of, done)| done > now && may_ask(of) && self.is_running(of)).count()
    }

    fn close_windows(&self, programs: &[Running]) {
        programs.iter().for_each(|p| self.note(format!("closed the windows of {}", p.pid)));
    }

    fn end(&self, program: &Running) {
        let now = self.clock.get();
        let mut ended = None;
        self.change(program.pid, |p| {
            if p.can_be_closed {
                p.gone_at = Some(now);
                ended = Some(p.clone());
            }
        });
        self.note(format!("ended {}", program.pid));
        if let Some(p) = ended.filter(|p| p.tries_left > 0 && self.is_running(p.is.parent)) {
            let mut programs = self.programs.borrow_mut();
            let pid = 100 + programs.len() as u32;
            programs.push(Program {
                is: Running { pid, age: Duration::ZERO, ..p.is },
                started_at: now + Duration::from_millis(400),
                gone_at: None,
                tries_left: p.tries_left - 1,
                ..p
            });
        }
    }

    fn wait(&self, time: Duration) {
        self.clock.set(self.clock.get() + time);
    }

    fn start(&self, exe: &Path, args: &[&str]) -> Result<()> {
        if self.starting_fails.get() {
            bail!("blocked");
        }
        self.note(format!("started {} {}", exe.display(), args.join(" ")).trim_end().into());
        Ok(())
    }

    fn remove_when_free(&self, file: &Path, then_folder: Option<&Path>) {
        let folder = then_folder.map_or("nothing else".into(), |f| f.display().to_string());
        self.note(format!("later removes {} and {folder}", file.display()));
    }

    fn registered_dir(&self) -> Option<PathBuf> {
        self.registered.borrow().clone()
    }

    fn register(&self, entry: &UninstallEntry) -> Result<()> {
        if self.registering_fails.get() {
            bail!("the registry said no");
        }
        *self.registered.borrow_mut() = Some(PathBuf::from(&entry.install_location));
        Ok(())
    }

    fn unregister(&self) -> Result<()> {
        if self.registering_fails.get() {
            bail!("the registry said no");
        }
        *self.registered.borrow_mut() = None;
        Ok(())
    }

    fn autostart(&self) -> Vec<(&'static str, String)> {
        self.autostart.borrow().clone()
    }

    fn set_autostart(&self, app_exe: Option<&Path>) -> Result<()> {
        *self.autostart.borrow_mut() =
            app_exe.map(|exe| (RUN_VALUE_NAME, autostart_command_line(exe))).into_iter().collect();
        Ok(())
    }

    fn remove_autostart(&self, name: &str) -> Result<()> {
        if self.autostart_is_protected.get() {
            bail!("the registry said no");
        }
        self.autostart.borrow_mut().retain(|(n, _)| *n != name);
        Ok(())
    }
}

/// A user in front of the window: waits, and after a while gives an answer.
struct User {
    answers: Option<(Duration, Answer)>,
    was_asked: Vec<Busy>,
    /// A program file, and what was in it when files began to be swapped and when that was done.
    watched: PathBuf,
    swaps: Vec<(bool, Vec<u8>)>,
}

impl Front for User {
    fn progress(&mut self, percent: u32, text: &str) {
        assert!(percent <= 100 && !text.is_empty());
    }

    fn busy(&mut self, what: Busy, waited: Duration) -> Answer {
        assert!(waited < Duration::from_secs(3600), "setup waits for ever");
        if self.was_asked.last() != Some(&what) {
            self.was_asked.push(what);
        }
        match self.answers {
            Some((after, answer)) if waited >= after => answer,
            _ => Answer::Wait,
        }
    }

    fn swapping(&mut self, now: bool) {
        self.swaps.push((now, fs::read(&self.watched).unwrap_or_default()));
    }
}

/// A user with their folders, a computer and a downloaded setup.
struct World {
    dir: TestDir,
    computer: StandIn,
    folders: UserFolders,
    front: User,
}

const PAYLOAD: [&str; 8] = [
    "LumaClip.exe",
    "ffmpeg.exe",
    "ffprobe.exe",
    "avcodec-63.dll",
    "LUMACLIP-LICENSE.txt",
    "THIRD-PARTY-NOTICES.txt",
    "FFMPEG-LICENSE.txt",
    "FFMPEG-README.txt",
];

impl World {
    fn new(name: &str) -> Self {
        let dir = TestDir::new(name);
        let folders = UserFolders {
            desktops: vec![dir.join("Desktop")],
            programs: vec![dir.join("Programs")],
            roaming: Some(dir.join("Roaming")),
            local: Some(dir.join("Local")),
        };
        write_setup(&dir.join("LumaClipSetup.exe"), &PAYLOAD.map(|name| (name, program("new"))));
        let front =
            User { answers: None, was_asked: Vec::new(), watched: PathBuf::new(), swaps: Vec::new() };
        Self { dir, computer: StandIn::default(), folders, front }
    }

    /// The folder setup would pick by itself. LumaClip keeps its own data in there too.
    fn usual_dir(&self) -> PathBuf {
        self.dir.join(r"Local\LumaClip")
    }

    /// A LumaClip 1.2.1, which left no list of its files, with files of the user next to it.
    fn put_old_lumaclip_in(&self, dir: &Path) {
        let own = ["LumaClip.exe", "ffmpeg.exe", "ffprobe.exe", "avcodec-62.dll", "LumaClipUninstaller.exe"];
        for name in own.into_iter().chain(["FFMPEG-LICENSE.txt"]) {
            write(dir.join(name), program("old"));
        }
        for name in FOREIGN_FILES {
            write(dir.join(name), "not LumaClip's");
        }
    }

    fn config(&self, install_dir: &Path) -> InstallConfig {
        InstallConfig {
            install_dir: install_dir.to_path_buf(),
            create_desktop_shortcut: true,
            create_start_menu_shortcuts: true,
            autostart_app: false,
            launch_app: true,
            portable_test: false,
        }
    }

    fn install(&mut self, dir: &Path) -> Result<Vec<String>> {
        self.install_with(&self.config(dir))
    }

    fn install_with(&mut self, cfg: &InstallConfig) -> Result<Vec<String>> {
        let setup = self.dir.join("LumaClipSetup.exe");
        perform_install(cfg, &setup, &self.folders, &self.computer, &mut self.front)
    }

    /// Uninstalls with the uninstaller that is in the folder.
    fn uninstall(&mut self, dir: &Path) -> Result<Vec<String>> {
        let own_exe = dir.join(UNINSTALLER_EXE_NAME);
        perform_uninstall(dir, Some(&own_exe), &self.folders, &self.computer, &mut self.front)
    }

    fn desktop_shortcut(&self) -> PathBuf {
        self.dir.join(r"Desktop\LumaClip.lnk")
    }
}

/// Files that look like they could be LumaClip's and are not.
const FOREIGN_FILES: [&str; 5] =
    ["mine.dll", "avcodec-old.dll", "notes.txt", "LumaClip.txt", r"clips\avcodec-62.dll"];

fn assert_is_new_lumaclip(dir: &Path) {
    for name in PAYLOAD {
        assert_eq!(fs::read(dir.join(name)).unwrap(), program("new"), "{name}");
    }
    assert_eq!(fs::read(dir.join(UNINSTALLER_EXE_NAME)).unwrap(), program_header());
}

/// Keeps a file open the way a virus scanner or a running program does: nobody can replace it.
fn hold_open(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path).unwrap()
}
