//! Programs that are running: finding LumaClip and its FFmpeg, asking LumaClip to quit, ending
//! and starting programs. What is done with them is decided in `make_way.rs`.

use crate::computer::Running;
use crate::folders::{paths_refer_same_file, windows_dir};
use crate::*;
use std::process::Command;
use std::time::{Duration, SystemTime};
use windows::core::PWSTR;
use windows::Win32::Foundation::{BOOL, FILETIME, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
    WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::Shell::IsUserAnAdmin;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GetPropW, GetWindowThreadProcessId, PostMessageW,
    RegisterWindowMessageW, WM_CLOSE,
};

pub(crate) fn find_running(names: &[&str]) -> Result<Vec<Running>> {
    let self_pid = std::process::id();
    let mut found = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
            .context("CreateToolhelp32Snapshot failed")?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe = String::from_utf16_lossy(&entry.szExeFile[..end]);
                let pid = entry.th32ProcessID;
                if pid != self_pid && names.iter().any(|target| exe.eq_ignore_ascii_case(target)) {
                    let (path, age) = path_and_age(pid);
                    let parent = entry.th32ParentProcessID;
                    found.push(Running { pid, name: exe, path, parent, age });
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    Ok(found)
}

fn path_and_age(pid: u32) -> (Option<PathBuf>, Duration) {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (None, Duration::ZERO);
        };
        let answer = (image_path(process), age(process));
        let _ = CloseHandle(process);
        answer
    }
}

fn image_path(process: HANDLE) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
            .ok()?;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

fn age(process: HANDLE) -> Duration {
    // Windows counts in steps of 100 ns since 1601.
    const UNIX_EPOCH_IN_FILETIME: u64 = 116_444_736_000_000_000;
    let [mut started, mut ended, mut kernel, mut user] = [FILETIME::default(); 4];
    let read = unsafe { GetProcessTimes(process, &mut started, &mut ended, &mut kernel, &mut user) };
    if read.is_err() {
        return Duration::ZERO;
    }
    let started = (started.dwHighDateTime as u64) << 32 | started.dwLowDateTime as u64;
    let since_1970 = Duration::from_nanos(started.saturating_sub(UNIX_EPOCH_IN_FILETIME) * 100);
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH + since_1970)
        .unwrap_or_default()
}

/// The windows of a class in this session, each with the process it belongs to.
fn windows_of_class(class: PCWSTR) -> Vec<(HWND, u32)> {
    let mut found = Vec::new();
    let mut hwnd = HWND::default();
    unsafe {
        while let Ok(next) = FindWindowExW(None, hwnd, class, PCWSTR::null()) {
            let mut pid = 0u32;
            GetWindowThreadProcessId(next, Some(&mut pid));
            found.push((next, pid));
            hwnd = next;
        }
    }
    found
}

/// Asks the LumaClip whose tray window has class `tray_class` to quit, as "Quit" in its
/// tray menu does. Returns the id of the process that was asked, if one that understands
/// the request was found and `may_ask` allows it; an older LumaClip has the window but not
/// the property and is left to the caller.
pub(crate) fn request_graceful_quit(
    tray_class: PCWSTR,
    may_ask: &dyn Fn(u32) -> bool,
) -> Option<u32> {
    let understands = |hwnd| unsafe { !GetPropW(hwnd, ACCEPTS_QUIT_PROP).0.is_null() };
    let (hwnd, pid) = windows_of_class(tray_class)
        .into_iter()
        .find(|&(hwnd, pid)| pid != 0 && may_ask(pid) && understands(hwnd))?;
    unsafe {
        let quit = RegisterWindowMessageW(QUIT_MSG_NAME);
        if quit == 0 {
            return None;
        }
        PostMessageW(hwnd, quit, WPARAM(0), LPARAM(0)).ok()?;
    }
    Some(pid)
}

/// The number that LumaClip keeps on its tray window: how many exports and posts are waiting
/// or running. It is not there when there are none, nor in a LumaClip up to 1.2.1.
pub(crate) fn unfinished_jobs(tray_class: PCWSTR, may_ask: &dyn Fn(u32) -> bool) -> usize {
    windows_of_class(tray_class)
        .into_iter()
        .filter(|&(_, pid)| may_ask(pid))
        .map(|(hwnd, _)| unsafe { GetPropW(hwnd, UNFINISHED_JOBS_PROP) }.0 as usize)
        .sum()
}

unsafe extern "system" fn enum_close_matching_pid(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let target_pids = &*(lparam.0 as *const Vec<u32>);
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != 0 && target_pids.contains(&pid) {
        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    BOOL(1)
}

pub(crate) fn close_windows(programs: &[Running]) {
    let pids: Vec<u32> = programs.iter().map(|p| p.pid).collect();
    unsafe {
        let _ = EnumWindows(
            Some(enum_close_matching_pid),
            LPARAM(&pids as *const Vec<u32> as isize),
        );
    }
}

/// How a program that setup ends has ended, for the one that started it. Never 0: every
/// LumaClip since 1.0 takes an FFmpeg that ended with 0 for a finished export, whatever is in
/// the file, and then puts that file in the place of the clip or deletes the original.
const ENDED_BY_SETUP: u32 = 1;

/// Ends a program. Its number may have gone to another one since it was found, so the file it
/// runs from is compared first.
pub(crate) fn end(program: &Running) {
    unsafe {
        let rights = PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
        let Ok(process) = OpenProcess(rights, false, program.pid) else { return };
        let still_it = match (&program.path, image_path(process)) {
            (Some(then), Some(now)) => paths_refer_same_file(then, &now),
            _ => false,
        };
        if still_it {
            let _ = TerminateProcess(process, ENDED_BY_SETUP);
            let _ = WaitForSingleObject(process, 2000);
        }
        let _ = CloseHandle(process);
    }
}

/// Starts a program with the user's own rights. A setup that was run as administrator would
/// pass its rights on, and a later one could not close the LumaClip it started.
pub(crate) fn start(exe: &Path, args: &[&str]) -> Result<()> {
    let elevated = unsafe { IsUserAnAdmin() }.as_bool();
    let mut command = if elevated {
        // Explorer hands the file to the Explorer that is running, which has the user's
        // rights. Arguments cannot be passed that way.
        let mut explorer = Command::new(windows_dir()?.join("explorer.exe"));
        explorer.arg(exe);
        explorer
    } else {
        let mut program = Command::new(exe);
        program.args(args);
        if let Some(dir) = exe.parent() {
            program.current_dir(dir);
        }
        program
    };
    command
        .spawn()
        .map(|_| ())
        .with_context(|| format!("{} could not be started", exe.display()))
}
