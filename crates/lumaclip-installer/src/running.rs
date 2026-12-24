//! A LumaClip that is running: finding it, asking it to quit, ending it.

use crate::*;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetPropW, GetWindowThreadProcessId, PostMessageW,
    RegisterWindowMessageW, WM_CLOSE,
};

pub(crate) unsafe extern "system" fn enum_close_matching_pid(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let target_pids = &*(lparam.0 as *const Vec<u32>);
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != 0 && target_pids.contains(&pid) {
        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    BOOL(1)
}

pub(crate) fn find_pids_by_exe_names(names: &[&str]) -> Result<Vec<u32>> {
    let self_pid = std::process::id();
    let mut pids = Vec::new();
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
                if entry.th32ProcessID != self_pid
                    && names.iter().any(|target| exe.eq_ignore_ascii_case(target))
                {
                    pids.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    Ok(pids)
}

/// How long a LumaClip that was asked to quit gets to write a recording in progress and
/// finish its saves before it is ended like one that was not asked.
pub(crate) const GRACEFUL_QUIT_WAIT: Duration = Duration::from_secs(30);

/// Asks the LumaClip whose tray window has class `tray_class` to quit, as "Quit" in its
/// tray menu does. Returns the id of the process that was asked, if one that understands
/// the request was found; an older LumaClip has the window but not the property and is
/// left to the caller.
pub(crate) fn request_graceful_quit(tray_class: PCWSTR) -> Option<u32> {
    unsafe {
        let hwnd = FindWindowW(tray_class, PCWSTR::null()).ok()?;
        if hwnd.0.is_null() || GetPropW(hwnd, ACCEPTS_QUIT_PROP).0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let quit = RegisterWindowMessageW(QUIT_MSG_NAME);
        if pid == 0 || quit == 0 {
            return None;
        }
        PostMessageW(hwnd, quit, WPARAM(0), LPARAM(0)).ok()?;
        Some(pid)
    }
}

/// `note`: told what is being waited for once a LumaClip was asked to quit.
pub(crate) fn stop_running_lumaclip_processes(mut note: impl FnMut(&str)) -> Result<()> {
    let targets = [APP_EXE_NAME, LEGACY_STUDIO_EXE_NAME, LEGACY_DAEMON_EXE_NAME];
    if find_pids_by_exe_names(&targets)?.is_empty() {
        return Ok(());
    }

    // Ending the process cuts off a save that is being written, and leaves a recording
    // in progress to be recovered at the next start. A LumaClip that can be asked to quit
    // is asked first and given time. Only that one process is waited for: a LumaClip in
    // another user's session cannot be asked and would use up the whole wait.
    if let Some(asked) = request_graceful_quit(TRAY_WINDOW_CLASS) {
        note("Waiting for LumaClip to finish saving and close...");
        let deadline = Instant::now() + GRACEFUL_QUIT_WAIT;
        while Instant::now() < deadline && find_pids_by_exe_names(&targets)?.contains(&asked) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let pids = find_pids_by_exe_names(&targets)?;
    if pids.is_empty() {
        std::thread::sleep(Duration::from_millis(120));
        return Ok(());
    }

    // First ask top-level windows to close gracefully.
    unsafe {
        let _ = EnumWindows(
            Some(enum_close_matching_pid),
            LPARAM(&pids as *const Vec<u32> as isize),
        );
    }

    let deadline = Instant::now() + Duration::from_millis(900);
    while Instant::now() < deadline {
        if find_pids_by_exe_names(&targets)?.is_empty() {
            std::thread::sleep(Duration::from_millis(120));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(75));
    }

    // Force-terminate any remaining LumaClip processes so binary replacement succeeds.
    for pid in find_pids_by_exe_names(&targets)? {
        unsafe {
            if let Ok(hproc) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) {
                let _ = TerminateProcess(hproc, 0);
                let _ = WaitForSingleObject(hproc, 2000);
                let _ = CloseHandle(hproc);
            }
        }
    }

    std::thread::sleep(Duration::from_millis(180));
    Ok(())
}
