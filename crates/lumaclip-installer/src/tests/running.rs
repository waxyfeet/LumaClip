//! The parts that ask Windows, tried out on windows, programs and files of the test itself.

use super::*;
use crate::files::is_in_use;
use crate::folders::system32_dir;
use crate::registration::{create_shortcut, remove_shortcuts_into, shortcut_target};
use crate::running::{end, find_running, request_graceful_quit, unfinished_jobs};
use std::ffi::c_void;
use std::process::{Command, Stdio};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostMessageW, RegisterClassW,
    RegisterWindowMessageW, MSG, WM_APP, WNDCLASSW, WS_OVERLAPPED,
};

unsafe extern "system" fn stand_in_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// A window like LumaClip's tray window, under a class name of its own so that the
/// test can never reach a LumaClip that is really running. Sends its handle when it
/// is up, and at the end whether the request to quit arrived.
fn tray_stand_in(
    class_name: String,
    accepts_quit: bool,
    jobs: usize,
) -> (isize, std::sync::mpsc::Receiver<bool>) {
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, SetPropW};
    let (up_tx, up_rx) = std::sync::mpsc::channel();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || unsafe {
        let class = to_wide(&class_name);
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(stand_in_wnd_proc),
            hInstance: hinst,
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(class.as_ptr()),
            w!("stand-in"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            hinst,
            None,
        )
        .unwrap();
        if accepts_quit {
            SetPropW(hwnd, ACCEPTS_QUIT_PROP, HANDLE(1 as *mut c_void)).unwrap();
        }
        if jobs > 0 {
            SetPropW(hwnd, UNFINISHED_JOBS_PROP, HANDLE(jobs as *mut c_void)).unwrap();
        }
        let quit = RegisterWindowMessageW(QUIT_MSG_NAME);
        up_tx.send(hwnd.0 as isize).unwrap();
        let mut msg = MSG::default();
        let mut seen = false;
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == quit {
                seen = true;
                break;
            }
            if msg.message == WM_APP + 99 {
                break; // the test is done with this window
            }
            DispatchMessageW(&msg);
        }
        let _ = DestroyWindow(hwnd);
        seen_tx.send(seen).unwrap();
    });
    (up_rx.recv().unwrap(), seen_rx)
}

fn let_go(window: isize) {
    unsafe {
        PostMessageW(HWND(window as *mut c_void), WM_APP + 99, WPARAM(0), LPARAM(0)).unwrap();
    }
}

#[test]
fn a_running_lumaclip_is_asked_to_quit_only_if_it_understands_the_request() {
    let wait = Duration::from_secs(10);
    let own_pid = std::process::id();
    // One that understands: asked, and the request arrives in its message loop.
    let class = format!("LumaClipTestTrayNew{own_pid}");
    let (_window, seen) = tray_stand_in(class.clone(), true, 0);
    let wide = to_wide(&class);
    assert_eq!(
        request_graceful_quit(PCWSTR(wide.as_ptr()), &|pid| pid == own_pid),
        Some(own_pid),
        "the process that owns the window is the one to wait for"
    );
    assert!(seen.recv_timeout(wait).unwrap(), "the request did not arrive");

    // An older one (the window, but not the property): not asked, nothing is posted.
    let class = format!("LumaClipTestTrayOld{own_pid}");
    let (window, seen) = tray_stand_in(class.clone(), false, 0);
    let wide = to_wide(&class);
    assert_eq!(request_graceful_quit(PCWSTR(wide.as_ptr()), &|_| true), None);
    let_go(window);
    assert!(!seen.recv_timeout(wait).unwrap(), "a request was posted to it");

    // One that is not to be asked.
    let class = format!("LumaClipTestTrayOther{own_pid}");
    let (window, seen) = tray_stand_in(class.clone(), true, 0);
    let wide = to_wide(&class);
    assert_eq!(request_graceful_quit(PCWSTR(wide.as_ptr()), &|_| false), None);
    let_go(window);
    assert!(!seen.recv_timeout(wait).unwrap(), "a request was posted to it");

    // None running at all.
    let wide = to_wide(&format!("LumaClipTestTrayNone{own_pid}"));
    assert_eq!(request_graceful_quit(PCWSTR(wide.as_ptr()), &|_| true), None);
}

#[test]
fn lumaclip_says_how_many_exports_and_posts_it_has() {
    let own_pid = std::process::id();
    for jobs in [0, 1, 3] {
        let class = format!("LumaClipTestTrayJobs{jobs}x{own_pid}");
        let (window, seen) = tray_stand_in(class.clone(), true, jobs);
        let wide = to_wide(&class);
        assert_eq!(unfinished_jobs(PCWSTR(wide.as_ptr()), &|pid| pid == own_pid), jobs);
        assert_eq!(unfinished_jobs(PCWSTR(wide.as_ptr()), &|_| false), 0, "not its LumaClip");
        let_go(window);
        assert!(!seen.recv_timeout(Duration::from_secs(10)).unwrap(), "only looked at");
        assert_eq!(unfinished_jobs(PCWSTR(wide.as_ptr()), &|_| true), 0, "the window is gone");
    }
}

#[test]
fn a_program_is_found_with_its_file_and_only_that_one_is_ended() {
    let ping = system32_dir().unwrap().join("ping.exe");
    let mut child = Command::new(&ping)
        .args(["127.0.0.1", "-n", "30"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let found = find_running(&["PING.EXE"]).unwrap();
    let ours = found.into_iter().find(|p| p.pid == child.id()).expect("the program is running");
    let path = ours.path.clone().unwrap();
    assert!(path.to_string_lossy().eq_ignore_ascii_case(&ping.to_string_lossy()), "{path:?}");
    assert!(ours.age >= Duration::from_millis(400) && ours.age < Duration::from_secs(20), "{:?}", ours.age);
    assert_eq!(ours.parent, std::process::id());

    // The number belongs to another program by now: not touched.
    end(&Running { path: Some(PathBuf::from(r"C:\LumaClip\ffmpeg.exe")), ..ours.clone() });
    end(&Running { path: None, ..ours.clone() });
    std::thread::sleep(Duration::from_millis(200));
    assert!(child.try_wait().unwrap().is_none());

    // LumaClip takes an FFmpeg that ended with 0 for a finished export.
    end(&ours);
    assert_eq!(child.wait().unwrap().code(), Some(1));
    assert!(!find_running(&["ping.exe"]).unwrap().iter().any(|p| p.pid == ours.pid));
}

#[test]
fn the_file_of_a_running_program_is_in_use() {
    let dir = TestDir::new("in_use");
    assert!(is_in_use(&std::env::current_exe().unwrap()));
    assert!(!is_in_use(&write(dir.join("free.exe"), "x")));
    assert!(!is_in_use(&dir.join("missing.exe")));
}

#[test]
fn a_shortcut_is_removed_only_if_it_leads_into_the_folder() {
    let dir = TestDir::new("shortcuts");
    let (ours, theirs) = (dir.join(r"LumaClip\LumaClip.exe"), dir.join(r"Other\LumaClip.exe"));
    let user = UserFolders {
        desktops: vec![dir.join("Desktop"), dir.join("Old Desktop")],
        programs: vec![dir.join("Programs")],
        ..Default::default()
    };
    let make = |lnk: &str, target: &Path| {
        create_shortcut(&dir.join(lnk), target, "--uninstall", &dir.0, "A test", target).unwrap();
        assert_eq!(shortcut_target(&dir.join(lnk)).as_deref(), Some(target), "{lnk}");
    };
    // Neither of the programs exists: a shortcut that leads nowhere is read as well.
    make(r"Desktop\LumaClip.lnk", &theirs);
    make(r"Old Desktop\LumaClip.lnk", &ours);
    make(r"Programs\LumaClip\LumaClip.lnk", &ours);
    make(r"Programs\LumaClip\LumaClip Studio.lnk", &ours);
    write(dir.join(r"Desktop\LumaClip Studio.lnk"), "not a shortcut");

    // An update first takes away what only earlier versions made.
    remove_shortcuts_into(&dir.join("LumaClip"), &user, true);
    assert!(!dir.join(r"Old Desktop\LumaClip.lnk").exists());
    assert_eq!(names_in(&dir.join("Programs")), [r"LumaClip\", r"LumaClip\LumaClip.lnk"]);

    remove_shortcuts_into(&dir.join("LumaClip"), &user, false);
    assert!(!dir.join(r"Programs\LumaClip").exists());
    assert_eq!(names_in(&dir.join("Desktop")), ["LumaClip Studio.lnk", "LumaClip.lnk"]);
    assert_eq!(shortcut_target(&dir.join("missing.lnk")), None);
}
