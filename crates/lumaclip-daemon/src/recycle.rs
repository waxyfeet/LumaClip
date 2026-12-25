//! Moving files to the Windows Recycle Bin.
//!
//! A file that Windows cannot put into the bin it deletes for good, and it only asks in a
//! window of its own, which must not open while somebody plays. So LumaClip asks itself,
//! three times: before (is there a bin for this file?), while Windows is at it (it says how
//! it is about to delete the file, and can be stopped) and afterwards (where is it now?).

use anyhow::{Context, Result};
use std::cell::Cell;
use std::collections::HashMap;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;
use std::time::Duration;
use windows::core::{implement, w, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_LOCK_VIOLATION, ERROR_NOT_READY,
    ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION, ERROR_WRITE_PROTECT, E_ABORT, MAX_PATH,
    WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD,
};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl,
    IShellItem, SHCreateItemFromParsingName, COPYENGINE_E_ACCESSDENIED_READONLY,
    COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_PATH_NOT_FOUND_SRC,
    COPYENGINE_E_RECYCLE_BIN_NOT_FOUND, COPYENGINE_E_RECYCLE_FORCE_NUKE,
    COPYENGINE_E_RECYCLE_PATH_TOO_LONG, COPYENGINE_E_RECYCLE_SIZE_TOO_BIG,
    COPYENGINE_E_RECYCLE_UNKNOWN_ERROR, COPYENGINE_E_SHARING_VIOLATION_SRC, FILEOPERATION_FLAGS,
    FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FOF_NO_UI, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};

/// Free bytes on the drive that holds a folder.
pub use lumaclip_buffer::free_space_bytes;

/// What became of a file that was to be removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// In the Recycle Bin, from where Windows can put it back.
    Recycled,
    /// Deleted for good: the drive has no Recycle Bin, or the caller asked for that.
    Deleted,
    /// It was not there any more.
    AlreadyGone,
}

/// Why a file was not removed. Its text is for the user and follows "was not deleted:".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotRemoved {
    /// There is no Recycle Bin for it: it could only be deleted for good.
    NoRecycleBin,
    IsOpen,
    NotAllowed,
    PlaceIsAway,
    /// Nothing is known about the file then: it can still go later.
    NoAnswer,
    /// Anything else, with Windows' own number for it.
    Failed(HRESULT),
}

impl std::fmt::Display for NotRemoved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoRecycleBin => f.write_str("Windows cannot put it into the Recycle Bin"),
            Self::IsOpen => f.write_str("another program has the file open"),
            Self::NotAllowed => f.write_str("Windows does not let LumaClip remove the file"),
            Self::PlaceIsAway => f.write_str("its drive or folder is not there"),
            Self::NoAnswer => f.write_str("Windows does not answer"),
            Self::Failed(code) => write!(f, "Windows could not remove the file ({:#010x})", code.0),
        }
    }
}

impl std::error::Error for NotRemoved {}

impl From<HRESULT> for NotRemoved {
    fn from(code: HRESULT) -> Self {
        let is = |errors: &[WIN32_ERROR]| errors.iter().any(|e| code == e.to_hresult());
        match code {
            COPYENGINE_E_RECYCLE_BIN_NOT_FOUND
            | COPYENGINE_E_RECYCLE_FORCE_NUKE
            | COPYENGINE_E_RECYCLE_PATH_TOO_LONG
            | COPYENGINE_E_RECYCLE_SIZE_TOO_BIG
            | COPYENGINE_E_RECYCLE_UNKNOWN_ERROR => Self::NoRecycleBin,
            COPYENGINE_E_SHARING_VIOLATION_SRC => Self::IsOpen,
            COPYENGINE_E_ACCESS_DENIED_SRC | COPYENGINE_E_ACCESSDENIED_READONLY => Self::NotAllowed,
            COPYENGINE_E_PATH_NOT_FOUND_SRC => Self::PlaceIsAway,
            _ if is(&[ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION]) => Self::IsOpen,
            _ if is(&[ERROR_ACCESS_DENIED, ERROR_WRITE_PROTECT]) => Self::NotAllowed,
            _ if is(&[ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_NOT_READY]) => Self::PlaceIsAway,
            _ => Self::Failed(code),
        }
    }
}

// ---------------------------------------------------------------------------------------
// Before: is there a bin for this file?

/// Files that Windows refused to put into the bin although everything said that it could.
/// The user hears of that, and the next time he is told beforehand that the file will be
/// deleted for good. Otherwise he could never get rid of it.
static REFUSED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// What decides whether Windows puts a file into the Recycle Bin.
#[derive(Debug, Clone, Copy)]
struct Facts {
    /// Built-in and external disks have a bin. Memory cards, USB sticks and network shares
    /// have none.
    is_a_disk: bool,
    /// "Don't move files to the Recycle Bin", for this drive or by a rule for the computer.
    is_switched_off: bool,
    bin_bytes: u64,
    file_bytes: u64,
    /// The bin does not take a file with a very long path.
    path_length: usize,
}

fn goes_to_the_bin(facts: Facts) -> bool {
    facts.is_a_disk
        && !facts.is_switched_off
        && facts.file_bytes <= facts.bin_bytes
        && facts.path_length < MAX_PATH as usize
}

/// How large Windows makes the bin of a drive until the user says otherwise: a tenth of the
/// first 40 GB and a twentieth of the rest.
fn usual_bin_bytes(drive_bytes: u64) -> u64 {
    let first = drive_bytes.min(40 << 30);
    first / 10 + (drive_bytes - first) / 20
}

/// Whether `path` goes to the Recycle Bin when it is deleted.
pub fn has_recycle_bin(path: &Path) -> bool {
    Bins::default().turns_away(path).is_none()
}

/// The Recycle Bins, asked about files that are deleted together. Windows makes room in a
/// full bin by throwing out what went in first, and that would be the first of these files.
/// So one that does not fit in with those before it is deleted for good, and they stay.
#[derive(Debug, Default, Clone)]
pub struct Bins {
    /// By drive: how much of its bin the files take that were let in.
    taken: HashMap<String, u64>,
}

impl Bins {
    /// Why `path` is deleted for good. `None`: it goes to the bin of its drive, and takes its
    /// room there.
    pub fn turns_away(&mut self, path: &Path) -> Option<ForGood> {
        let was_refused = REFUSED.lock().unwrap_or_else(|p| p.into_inner()).iter().any(|p| p == path);
        match facts_about(path) {
            Some((drive, facts)) if !was_refused => self.let_in(drive, facts).err(),
            _ => Some(ForGood::NoBin),
        }
    }

    fn let_in(&mut self, drive: String, facts: Facts) -> Result<(), ForGood> {
        if !goes_to_the_bin(Facts { file_bytes: 0, ..facts }) {
            return Err(ForGood::NoBin);
        }
        let taken = self.taken.entry(drive).or_default();
        let together = taken.saturating_add(facts.file_bytes);
        if !goes_to_the_bin(Facts { file_bytes: together, ..facts }) {
            return Err(ForGood::BinTooSmall);
        }
        *taken = together;
        Ok(())
    }
}

/// The drive's name for its bin, and what decides about the file.
fn facts_about(path: &Path) -> Option<(String, Facts)> {
    let drive = Drive::of(path)?;
    let bin = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{}", drive.id);
    let policies = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    let is_set = |hive, key, name| read_number(hive, key, name).is_some_and(|n| n != 0);
    let facts = Facts {
        is_a_disk: drive.is_a_disk,
        is_switched_off: is_set(HKEY_CURRENT_USER, &bin, w!("NukeOnDelete"))
            || is_set(HKEY_CURRENT_USER, policies, w!("NoRecycleFiles"))
            || is_set(HKEY_LOCAL_MACHINE, policies, w!("NoRecycleFiles")),
        bin_bytes: read_number(HKEY_CURRENT_USER, &bin, w!("MaxCapacity"))
            .map_or(usual_bin_bytes(drive.bytes), |mb| u64::from(mb) << 20),
        file_bytes: std::fs::metadata(path).map_or(0, |m| m.len()),
        path_length: for_the_shell(path).len() - 1,
    };
    Some((drive.id, facts))
}

struct Drive {
    is_a_disk: bool,
    /// `{...}`, under which Windows keeps the settings of the drive's bin.
    id: String,
    bytes: u64,
}

impl Drive {
    fn of(path: &Path) -> Option<Self> {
        /// From `winbase.h`; the crate has it under a feature that nothing else here needs.
        const DRIVE_FIXED: u32 = 3;
        let path = for_the_shell(path);
        // A network share has no bin, and one that is switched off takes long to answer.
        if path.starts_with(&[u16::from(b'\\'); 2]) {
            return None;
        }
        let mut root = [0u16; 1024];
        let mut volume = [0u16; 64];
        let mut bytes = 0u64;
        // SAFETY: every pointer is to a buffer above, which is given with its length and ends
        // with a zero when the call before it worked.
        unsafe {
            GetVolumePathNameW(PCWSTR(path.as_ptr()), &mut root).ok()?;
            let root = PCWSTR(root.as_ptr());
            GetVolumeNameForVolumeMountPointW(root, &mut volume).ok()?;
            GetDiskFreeSpaceExW(root, None, Some(&mut bytes), None).ok()?;
            // `\\?\Volume{...}\`
            let volume = PCWSTR(volume.as_ptr()).to_string().ok()?;
            let id = volume.get(volume.find('{')?..=volume.find('}')?)?.to_string();
            Some(Self { is_a_disk: GetDriveTypeW(root) == DRIVE_FIXED, id, bytes })
        }
    }
}

fn read_number(hive: HKEY, key: &str, name: PCWSTR) -> Option<u32> {
    let key: Vec<u16> = key.encode_utf16().chain([0]).collect();
    let mut number = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `number` has room for the `size` bytes that may be written.
    let answer = unsafe {
        RegGetValueW(
            hive,
            PCWSTR(key.as_ptr()),
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut number as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    answer.is_ok().then_some(number)
}

/// `path` as the shell takes it: ended with a zero, with `\` where somebody wrote "D:/Clips"
/// (the rest of Windows understands that, the shell does not), and without the `\\?\` that
/// it does not understand in front of a drive letter.
pub fn for_the_shell(path: &Path) -> Vec<u16> {
    const SLASH: u16 = b'/' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let wide: Vec<u16> =
        path.as_os_str().encode_wide().map(|c| if c == SLASH { BACKSLASH } else { c }).collect();
    let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
    let plain = match wide.strip_prefix(prefix.as_slice()) {
        Some(rest) if rest.get(1) == Some(&u16::from(b':')) => rest,
        _ => &wide,
    };
    plain.iter().copied().chain([0]).collect()
}

// ---------------------------------------------------------------------------------------
// While Windows is at it, and afterwards

/// What Windows said about the one file it was given.
#[derive(Debug, Clone, Copy, Default)]
struct Answer {
    /// It was about to delete the file for good and was stopped.
    was_for_good: bool,
    ended: Option<HRESULT>,
    is_in_the_bin: bool,
}

/// Listens to a delete and stops it when the file would not go to the Recycle Bin.
#[implement(IFileOperationProgressSink)]
struct OnlyIntoTheBin(Rc<Cell<Answer>>);

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for OnlyIntoTheBin_Impl {
    fn PreDeleteItem(&self, flags: u32, _: Option<&IShellItem>) -> windows::core::Result<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 != 0 {
            return Ok(());
        }
        self.0.set(Answer { was_for_good: true, ..self.0.get() });
        Err(E_ABORT.into())
    }

    fn PostDeleteItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        ended: HRESULT,
        in_the_bin: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        self.0.set(Answer {
            ended: Some(ended),
            is_in_the_bin: in_the_bin.is_some(),
            ..self.0.get()
        });
        Ok(())
    }

    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Option<&IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Option<&IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Option<&IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Option<&IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Longer than a drive takes to wake up. Whoever waits holds up the next save.
const WINDOWS_ANSWERS_WITHIN: Duration = Duration::from_secs(60);

/// Asks Windows to delete `path`. On a thread of its own, because the shell wants a COM
/// apartment of its kind and the caller's thread may be in another one.
fn ask_windows(path: &Path, flags: FILEOPERATION_FLAGS) -> Result<(windows::core::Result<()>, Answer)> {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: made only after `CoInitializeEx` worked on this thread.
            unsafe { CoUninitialize() }
        }
    }

    let path = for_the_shell(path);
    let ask = move || -> Result<_> {
        // SAFETY: the interfaces are made, used and let go of on this thread, inside the
        // apartment; `path` ends with a zero and lives as long as they do.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
            let _apartment = Apartment;
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
            operation.SetOperationFlags(flags)?;
            let answer = Rc::new(Cell::new(Answer::default()));
            let listener: IFileOperationProgressSink = OnlyIntoTheBin(answer.clone()).into();
            let file: windows::core::Result<IShellItem> =
                SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None);
            let performed = file
                .and_then(|file| operation.DeleteItem(&file, &listener))
                .and_then(|()| operation.PerformOperations());
            Ok((performed, answer.get()))
        }
    };
    let (tell, hear) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("lumaclip-recycle".into())
        .spawn(move || {
            let _ = tell.send(ask());
        })
        .context("could not start the thread that removes files")?;
    hear.recv_timeout(WINDOWS_ANSWERS_WITHIN).map_err(|_| NotRemoved::NoAnswer)?
}

/// What it all means for the file. `is_there_now`: an error when its place is away.
fn what_became_of_it(
    performed: windows::core::Result<()>,
    answer: Answer,
    is_there_now: Result<bool, NotRemoved>,
) -> Result<Removal, NotRemoved> {
    if !is_there_now? {
        // The second should never happen. If it does, it has to be said.
        return Ok(if answer.is_in_the_bin { Removal::Recycled } else { Removal::Deleted });
    }
    if answer.was_for_good {
        return Err(NotRemoved::NoRecycleBin);
    }
    Err(match (answer.ended, performed) {
        (Some(ended), _) if ended.is_err() => ended.into(),
        (_, Err(e)) => e.code().into(),
        (_, Ok(())) => NotRemoved::Failed(E_ABORT),
    })
}

/// `Ok(true)`: the file is there. An error: its folder or drive is not.
fn is_there(path: &Path) -> Result<bool, NotRemoved> {
    match path.try_exists() {
        Ok(false) if !path.parent().is_some_and(|folder| folder.is_dir()) => Err(NotRemoved::PlaceIsAway),
        Ok(there) => Ok(there),
        Err(e) => Err(why(&e)),
    }
}

fn why(e: &std::io::Error) -> NotRemoved {
    let code = e.raw_os_error().map_or(E_ABORT, |code| WIN32_ERROR(code as u32).to_hresult());
    NotRemoved::from(code)
}

/// Moves `path` to the Recycle Bin. A file that cannot go there is left alone and is an
/// error ([`NotRemoved::NoRecycleBin`]): deleting it for good is another decision
/// ([`delete_for_good`]).
pub fn to_recycle_bin(path: &Path) -> Result<Removal> {
    if !is_there(path)? {
        return Ok(Removal::AlreadyGone);
    }
    let (performed, answer) = ask_windows(path, FOF_NO_UI | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE)?;
    let became = what_became_of_it(performed, answer, is_there(path));
    match became {
        Err(NotRemoved::NoRecycleBin) => {
            REFUSED.lock().unwrap_or_else(|p| p.into_inner()).push(path.to_path_buf());
        }
        Ok(Removal::Deleted) => {
            tracing::error!("Windows deleted a file for good that was to go to the Recycle Bin: {}", path.display());
        }
        _ => {}
    }
    Ok(became?)
}

/// Deletes `path` for good.
pub fn delete_for_good(path: &Path) -> Result<Removal> {
    if !is_there(path)? {
        return Ok(Removal::AlreadyGone);
    }
    std::fs::remove_file(path).map_err(|e| why(&e))?;
    Ok(Removal::Deleted)
}

// ---------------------------------------------------------------------------------------
// What is done with a clip's file

/// Below this much free space the storage rule deletes for good: a file in the Recycle Bin
/// takes as much room as before, and the next recording needs it.
const NEARLY_FULL: u64 = 10 << 30;

/// Why a file is deleted for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForGood {
    /// There is no Recycle Bin for it.
    NoBin,
    /// It does not fit into the bin, or not together with the others.
    BinTooSmall,
    /// The drive is nearly full, which counts for the storage rule only.
    NearlyFull,
}

/// How long to wait before each new try when another program has the file open: a virus
/// scanner, or a picture that is being made of it, lets go soon.
const PATIENCE: [Duration; 3] =
    [Duration::from_millis(200), Duration::from_millis(500), Duration::from_millis(1000)];

/// Removes the file of a clip that the user deletes, the way he was told: into the Recycle
/// Bin or (`for_good`) not, even if it would have room for this one: then others that were
/// promised to it would have to go. Says whether the file is in the bin.
pub fn remove_as_told(path: &Path, for_good: bool) -> Result<bool> {
    let use_bin = !for_good && has_recycle_bin(path);
    remove(path, use_bin, for_good, &mut to_recycle_bin, &mut delete_for_good)
}

/// Removes the files of the clips that the storage rule takes in one go, and says of each
/// whether it is in the Recycle Bin: for good only when the bin does not take it together
/// with those before it, or when the drive is nearly full.
pub fn remover_by_the_rule() -> impl FnMut(&Path) -> Result<bool> {
    let mut bins = Bins::default();
    move |path| {
        let free = path.parent().and_then(free_space_bytes);
        remove_by_the_rule(path, free, &mut bins, &mut to_recycle_bin, &mut delete_for_good)
    }
}

fn remove_by_the_rule(
    path: &Path,
    free: Option<u64>,
    bins: &mut Bins,
    to_recycle_bin: &mut dyn FnMut(&Path) -> Result<Removal>,
    delete_for_good: &mut dyn FnMut(&Path) -> Result<Removal>,
) -> Result<bool> {
    let mut with_this_one = bins.clone();
    let for_good = nearly_full(free).or_else(|| with_this_one.turns_away(path));
    let is_in_the_bin = remove(path, for_good.is_none(), true, to_recycle_bin, delete_for_good)?;
    // One that did not get there takes no room from the next.
    if is_in_the_bin {
        *bins = with_this_one;
    }
    Ok(is_in_the_bin)
}

/// Why the storage rule deletes a file for good although there is a bin for it. `free`: what
/// is free on its drive then; `None` when that cannot be told, which is no reason to delete
/// anything for good.
pub fn nearly_full(free: Option<u64>) -> Option<ForGood> {
    free.is_some_and(|free| free < NEARLY_FULL).then_some(ForGood::NearlyFull)
}

fn remove(
    path: &Path,
    use_bin: bool,
    may_be_for_good: bool,
    to_recycle_bin: &mut dyn FnMut(&Path) -> Result<Removal>,
    delete_for_good: &mut dyn FnMut(&Path) -> Result<Removal>,
) -> Result<bool> {
    let patiently = |remove: &mut dyn FnMut(&Path) -> Result<Removal>| {
        for wait in PATIENCE {
            match remove(path) {
                Err(e) if e.downcast_ref() == Some(&NotRemoved::IsOpen) => std::thread::sleep(wait),
                done => return done,
            }
        }
        remove(path)
    };
    let mut done = if use_bin { patiently(to_recycle_bin) } else { Err(NotRemoved::NoRecycleBin.into()) };
    if may_be_for_good && matches!(&done, Err(e) if e.downcast_ref() == Some(&NotRemoved::NoRecycleBin)) {
        done = patiently(delete_for_good);
    }
    match done? {
        Removal::Recycled => Ok(true),
        Removal::Deleted => Ok(false),
        // Whoever asked looks for himself what that means for the clip.
        Removal::AlreadyGone => anyhow::bail!("its file is not there any more"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::S_OK;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("lumaclip_recycle_{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, name: &str) -> PathBuf {
            let file = self.0.join(name);
            std::fs::write(&file, b"video").unwrap();
            file
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn reason<T: std::fmt::Debug>(result: Result<T>) -> NotRemoved {
        *result.unwrap_err().downcast_ref().expect("one of the reasons")
    }

    /// Asks Windows for a plain delete, as it does by itself where there is no bin. The real
    /// Recycle Bin has no part in it, whatever goes wrong here.
    #[test]
    fn a_file_that_windows_is_about_to_delete_for_good_is_left_alone() {
        let dir = TestDir::new();
        let file = dir.file("clip.mp4");
        let (performed, answer) = ask_windows(&file, FOF_NO_UI).unwrap();
        assert!(answer.was_for_good && !answer.is_in_the_bin, "{answer:?} {performed:?}");
        assert!(file.exists());
        assert_eq!(what_became_of_it(performed, answer, is_there(&file)), Err(NotRemoved::NoRecycleBin));
    }

    /// The listener stops the delete, as in the test above.
    #[test]
    fn a_folder_that_was_written_with_other_slashes_is_the_same_one() {
        let dir = TestDir::new();
        let file = dir.file("clip.mp4");
        let written = Path::new(&dir.0.to_string_lossy().replace('\\', "/")).join("clip.mp4");
        let (performed, answer) = ask_windows(&written, FOF_NO_UI).unwrap();
        assert!(answer.was_for_good, "Windows did not find it: {performed:?}");
        assert!(file.exists());
        assert_eq!(for_the_shell(&written), for_the_shell(&file));
        assert!(Drive::of(Path::new("//no-such-server-lumaclip/share/clip.mp4")).is_none());
    }

    #[test]
    fn what_became_of_a_file_is_told_from_where_it_is() {
        let went = Answer { ended: Some(S_OK), is_in_the_bin: true, was_for_good: false };
        let failed = |code: HRESULT| Answer { ended: Some(code), ..Default::default() };
        let away = Err(NotRemoved::PlaceIsAway);
        for (performed, answer, is_there_now, became) in [
            (Ok(()), went, Ok(false), Ok(Removal::Recycled)),
            // Gone without being in the bin: not called recycled.
            (Ok(()), Answer::default(), Ok(false), Ok(Removal::Deleted)),
            // The drive was pulled out: nothing is known, and least of all that it is gone.
            (Ok(()), went, away, Err(NotRemoved::PlaceIsAway)),
            (Ok(()), failed(COPYENGINE_E_SHARING_VIOLATION_SRC), Ok(true), Err(NotRemoved::IsOpen)),
            (Ok(()), failed(COPYENGINE_E_RECYCLE_SIZE_TOO_BIG), Ok(true), Err(NotRemoved::NoRecycleBin)),
            (Err(ERROR_ACCESS_DENIED.into()), Answer::default(), Ok(true), Err(NotRemoved::NotAllowed)),
            // Windows says that it worked, and the file is where it was.
            (Ok(()), went, Ok(true), Err(NotRemoved::Failed(E_ABORT))),
        ] {
            assert_eq!(what_became_of_it(performed, answer, is_there_now), became, "{answer:?}");
        }
    }

    #[test]
    fn which_files_go_to_the_bin() {
        const GB: u64 = 1 << 30;
        let usual = Facts {
            is_a_disk: true,
            is_switched_off: false,
            bin_bytes: 50 * GB,
            file_bytes: GB,
            path_length: 80,
        };
        for (what, facts, goes) in [
            ("a clip on a disk", usual, true),
            ("on a memory card or a share", Facts { is_a_disk: false, ..usual }, false),
            ("the user does not want a bin", Facts { is_switched_off: true, ..usual }, false),
            ("as large as the bin", Facts { file_bytes: 50 * GB, ..usual }, true),
            ("larger than the bin", Facts { file_bytes: 50 * GB + 1, ..usual }, false),
            ("a path the shell cannot take", Facts { path_length: 260, ..usual }, false),
        ] {
            assert_eq!(goes_to_the_bin(facts), goes, "{what}");
        }
        assert_eq!(usual_bin_bytes(20 * GB), 2 * GB);
        assert_eq!(usual_bin_bytes(1000 * GB), 52 * GB);

        // Deleted together. Windows would throw the first ones out again for the last.
        let mut bins = Bins::default();
        for (drive, gb, facts, turned_away) in [
            ("{C}", 20, usual, None),
            ("{C}", 20, usual, None),
            ("{C}", 20, usual, Some(ForGood::BinTooSmall)),
            ("{D}", 20, usual, None),
            ("{C}", 10, usual, None),
            ("{C}", 1, usual, Some(ForGood::BinTooSmall)),
            ("{D}", 51, usual, Some(ForGood::BinTooSmall)),
            ("{E}", 1, Facts { is_switched_off: true, ..usual }, Some(ForGood::NoBin)),
        ] {
            let facts = Facts { file_bytes: gb * GB, ..facts };
            assert_eq!(bins.let_in(drive.into(), facts).err(), turned_away, "{gb} GB on {drive}");
        }
    }

    /// It is small enough for any bin, but the user was told otherwise.
    #[test]
    fn a_file_that_was_to_go_for_good_does_not_take_room_in_the_bin() {
        let dir = TestDir::new();
        let file = dir.file("clip.mp4");
        assert!(!remove_as_told(&file, true).unwrap());
        assert!(!file.exists());
    }

    #[test]
    fn windows_knows_the_drive_of_a_file() {
        let dir = TestDir::new();
        let drive = Drive::of(&dir.file("clip.mp4")).expect("the drive of the folder for temporary files");
        // Asked before the first clip: there is no folder yet.
        let not_yet = Drive::of(&dir.0.join("LumaClip").join("Clips")).unwrap();
        assert_eq!((&not_yet.id, not_yet.is_a_disk), (&drive.id, drive.is_a_disk));
        assert!(drive.id.starts_with('{') && drive.id.ends_with('}'), "{}", drive.id);
        assert_eq!(drive.id.len(), 38);
        assert!(drive.bytes > 0);
        assert!(Drive::of(Path::new(r"\\no-such-server-lumaclip\share\clip.mp4")).is_none());
        assert_eq!(for_the_shell(Path::new(r"\\?\D:\a.mp4")), for_the_shell(Path::new(r"D:\a.mp4")));
        assert_ne!(for_the_shell(Path::new(r"\\?\UNC\s\a.mp4")), for_the_shell(Path::new(r"UNC\s\a.mp4")));
    }

    /// The real Recycle Bin has no part in it: only how large it is.
    #[test]
    fn the_storage_rule_uses_the_bin_as_long_as_there_is_room() {
        let dir = TestDir::new();
        let (drive, facts) = facts_about(&dir.file("clip.mp4")).unwrap();
        // For two of these files.
        let mut bins = Bins::default();
        bins.taken.insert(drive, facts.bin_bytes - 2 * facts.file_bytes);
        let mut take = |free, bin: Result<Removal, NotRemoved>| {
            let file = dir.file("clip.mp4");
            remove_by_the_rule(&file, free, &mut bins, &mut |_| Ok(bin?), &mut |_| Ok(Removal::Deleted))
        };
        let enough = Some(NEARLY_FULL);
        assert!(take(enough, Ok(Removal::Recycled)).unwrap());
        // Three that do not get there: open, refused by Windows, and on a drive that is full.
        assert_eq!(reason(take(enough, Err(NotRemoved::NotAllowed))), NotRemoved::NotAllowed);
        assert!(!take(enough, Err(NotRemoved::NoRecycleBin)).unwrap());
        assert!(!take(Some(NEARLY_FULL - 1), Ok(Removal::Recycled)).unwrap());
        // So there is room for one more. Nobody can say how much is free on the drive.
        assert!(take(None, Ok(Removal::Recycled)).unwrap());
        assert!(!take(enough, Ok(Removal::Recycled)).unwrap(), "the first one would go for it");
    }

    #[test]
    fn a_file_is_deleted_for_good_only_where_that_is_what_was_said() {
        let file = Path::new("clip.mp4");
        for (what, use_bin, may_be_for_good, bin, expected, for_good_asked) in [
            ("the bin takes it", true, true, Ok(Removal::Recycled), Ok(true), false),
            ("the bin refuses, and that was said", true, true, Err(NotRemoved::NoRecycleBin), Ok(false), true),
            ("the bin refuses, and nobody knew", true, false, Err(NotRemoved::NoRecycleBin), Err(NotRemoved::NoRecycleBin), false),
            ("no bin, and that was said", false, true, Ok(Removal::Recycled), Ok(false), true),
            ("no bin since a moment ago", false, false, Ok(Removal::Recycled), Err(NotRemoved::NoRecycleBin), false),
            ("another reason is no reason", true, true, Err(NotRemoved::NotAllowed), Err(NotRemoved::NotAllowed), false),
        ] {
            let mut asked_bin = false;
            let mut asked_for_good = false;
            let done = remove(
                file,
                use_bin,
                may_be_for_good,
                &mut |_| {
                    asked_bin = true;
                    Ok(bin?)
                },
                &mut |_| {
                    asked_for_good = true;
                    Ok(Removal::Deleted)
                },
            );
            assert_eq!(done.map_err(|e| *e.downcast_ref::<NotRemoved>().unwrap()), expected, "{what}");
            assert_eq!((asked_bin, asked_for_good), (use_bin, for_good_asked), "{what}");
        }
        // A file that vanished in between is not one that was removed.
        let gone = remove(file, true, true, &mut |_| Ok(Removal::AlreadyGone), &mut |_| unreachable!());
        assert!(gone.is_err());
    }

    #[test]
    fn a_file_that_is_open_for_a_moment_is_tried_again() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = TestDir::new();
        let file = dir.file("clip.mp4");
        let open = |file: &Path| std::fs::OpenOptions::new().read(true).share_mode(1).open(file).unwrap();
        let mut no_bin = |_: &Path| -> Result<Removal> { unreachable!() };

        let scanner = open(&file);
        assert_eq!(reason(delete_for_good(&file)), NotRemoved::IsOpen);
        let lets_go = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(scanner);
        });
        assert!(!remove(&file, false, true, &mut no_bin, &mut delete_for_good).unwrap());
        assert!(!file.exists());
        lets_go.join().unwrap();

        // Somebody who does not let go: given up after a few tries, and said.
        let file = dir.file("other.mp4");
        let _player = open(&file);
        let mut tries = 0;
        let kept = remove(&file, false, true, &mut no_bin, &mut |file| {
            tries += 1;
            delete_for_good(file)
        });
        assert_eq!((reason(kept), tries), (NotRemoved::IsOpen, 1 + PATIENCE.len()));
        assert!(file.exists());
    }

    #[test]
    fn a_file_in_a_place_that_is_away_is_not_called_gone() {
        let dir = TestDir::new();
        let away = dir.0.join("card").join("clip.mp4");
        assert_eq!(reason(delete_for_good(&away)), NotRemoved::PlaceIsAway);
        assert_eq!(reason(to_recycle_bin(&away)), NotRemoved::PlaceIsAway);
        // In a folder that is there it is.
        assert_eq!(delete_for_good(&dir.0.join("gone.mp4")).unwrap(), Removal::AlreadyGone);
        assert_eq!(to_recycle_bin(&dir.0.join("gone.mp4")).unwrap(), Removal::AlreadyGone);
        assert_eq!(delete_for_good(&dir.file("clip.mp4")).unwrap(), Removal::Deleted);
    }

    #[test]
    fn the_reasons_are_said_in_words() {
        let say = |code: HRESULT| NotRemoved::from(code).to_string();
        assert_eq!(say(ERROR_SHARING_VIOLATION.to_hresult()), "another program has the file open");
        assert_eq!(say(ERROR_WRITE_PROTECT.to_hresult()), "Windows does not let LumaClip remove the file");
        assert_eq!(say(COPYENGINE_E_RECYCLE_FORCE_NUKE), "Windows cannot put it into the Recycle Bin");
        assert_eq!(say(E_ABORT), "Windows could not remove the file (0x80004004)");
    }

    /// Run it by hand. Afterwards a file "lumaclip-may-be-deleted.txt" is in the Recycle Bin,
    /// and "Restore" puts it back into a folder that is made again for it.
    #[test]
    #[ignore = "moves a small file to the real Recycle Bin and reads its settings"]
    fn a_file_goes_to_the_real_recycle_bin() {
        let dir = TestDir::new();
        let file = dir.file("lumaclip-may-be-deleted.txt");
        println!("{:?}", facts_about(&file));
        assert!(has_recycle_bin(&file), "switched off for this drive?");
        assert_eq!(to_recycle_bin(&file).unwrap(), Removal::Recycled);
        assert!(!file.exists());
    }
}
