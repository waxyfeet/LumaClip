use crate::bundle::{
    extract_bundle_entry, is_safe_bundle_entry_name, parse_appended_bundle, write_uninstaller_stub,
    BUNDLE_TRAILER_MAGIC,
};
use crate::folders::{
    default_install_dir_from, install_dir_from_text, is_path_inside_dir, normalize_install_dir,
    InstallPaths,
};
use crate::registration::{
    autostart_command_line, build_uninstall_entry, create_shortcut, quiet_uninstall_command_line,
    uninstall_command_line,
};
use crate::running::request_graceful_quit;
use crate::uninstall::{self_delete_command, self_delete_helper};
use crate::window::{load_embedded_icon, validate_embedded_payloads, PAYLOAD_ICON};
use crate::*;
use std::ffi::c_void;
use std::fs;
use std::io::Write;
use std::time::Duration;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DispatchMessageW, GetMessageW, PostMessageW,
    RegisterClassW, RegisterWindowMessageW, MSG, WM_APP, WNDCLASSW, WS_OVERLAPPED,
};

/// The icon file is shared with the app. The installer window takes its picture from
/// it, and Windows takes the sizes for the taskbar, the Start menu and shortcuts.
#[test]
fn the_app_icon_holds_the_sizes_windows_asks_for_and_loads() {
    let count = u16::from_le_bytes([PAYLOAD_ICON[4], PAYLOAD_ICON[5]]) as usize;
    let widths: Vec<u32> = (0..count)
        .map(|i| match PAYLOAD_ICON[6 + i * 16] {
            0 => 256,
            w => w as u32,
        })
        .collect();
    for wanted in [16, 24, 32, 48, 256] {
        assert!(widths.contains(&wanted), "no {wanted} px picture in icon.ico: {widths:?}");
    }
    for px in [16, 32, 256] {
        let icon = load_embedded_icon(px);
        assert!(!icon.is_invalid() && !icon.0.is_null(), "the {px} px picture did not load");
        unsafe {
            let _ = DestroyIcon(icon);
        }
    }
}

#[test]
fn install_dir_is_made_safe_for_the_dll_cleanup() {
    let root = std::env::temp_dir().join(format!("lumaclip_inst_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);

    // A folder that holds other things gets its own LumaClip subfolder.
    let games = root.join("Games");
    fs::create_dir_all(&games).unwrap();
    fs::write(games.join("other.dll"), b"x").unwrap();
    assert_eq!(normalize_install_dir(&games), games.join("LumaClip"));

    // An empty folder, a new folder, a folder named LumaClip and a previous install are
    // used as they are.
    let empty = root.join("Empty");
    fs::create_dir_all(&empty).unwrap();
    assert_eq!(normalize_install_dir(&empty), empty);
    assert_eq!(normalize_install_dir(&root.join("New")), root.join("New"));
    let named = root.join("LumaClip");
    fs::create_dir_all(named.join("LumaClip")).unwrap(); // app data lives in here
    assert_eq!(normalize_install_dir(&named), named);
    let previous = root.join("Apps");
    fs::create_dir_all(&previous).unwrap();
    fs::write(previous.join(APP_EXE_NAME), b"x").unwrap();
    assert_eq!(normalize_install_dir(&previous), previous);
    // An install from before the rename is upgraded in place, not nested.
    let legacy = root.join("OldApps");
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join(LEGACY_STUDIO_EXE_NAME), b"x").unwrap();
    assert_eq!(normalize_install_dir(&legacy), legacy);

    // Relative input becomes absolute.
    assert!(normalize_install_dir(Path::new("some_relative_dir")).is_absolute());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn only_the_ffmpeg_notices_may_be_non_executables_in_the_payload() {
    assert!(is_safe_bundle_entry_name("FFMPEG-LICENSE.txt"));
    assert!(is_safe_bundle_entry_name("ffmpeg-readme.TXT"));
    assert!(is_safe_bundle_entry_name("avcodec-62.dll"));
    assert!(!is_safe_bundle_entry_name("notes.txt"));
    assert!(!is_safe_bundle_entry_name("run.bat"));
    assert!(!is_safe_bundle_entry_name("..\\FFMPEG-LICENSE.txt"));
}

#[test]
fn the_uninstaller_never_opens_as_an_installer() {
    // Double-clicked in the install folder, or copied elsewhere under its own name.
    assert!(forced_uninstall_mode("LumaClipUninstaller.exe", false, true, false));
    assert!(forced_uninstall_mode("lumaclipuninstaller.EXE", false, false, false));
    // A payload-less copy under another name, inside the install folder.
    assert!(forced_uninstall_mode("copy.exe", false, true, false));
}

#[test]
fn a_damaged_installer_never_turns_into_an_uninstaller() {
    // Truncated download run from Downloads while LumaClip is installed: it must reach
    // the installer's "damaged" error, not remove the installation.
    assert!(!forced_uninstall_mode("LumaClipSetup.exe", false, false, false));
    assert!(!forced_uninstall_mode("Setup (1).exe", false, false, false));
    // Never in silent mode, whatever the name or place.
    assert!(!forced_uninstall_mode("LumaClipUninstaller.exe", false, true, true));
    assert!(!forced_uninstall_mode("LumaClipSetup.exe", false, true, true));
    // An intact installer is an installer, even if someone renamed it.
    assert!(!forced_uninstall_mode("LumaClipSetup.exe", true, true, false));
    assert!(!forced_uninstall_mode("LumaClipUninstaller.exe", true, true, false));
}

#[test]
fn an_upgrade_keeps_the_current_autostart_choice() {
    // First install: the installer's own default.
    assert!(autostart_choice(false, false, false, true));
    assert!(!autostart_choice(false, false, false, false));
    // Upgrade: whatever is set now, regardless of the default.
    assert!(autostart_choice(false, true, true, false));
    assert!(!autostart_choice(false, true, false, true));
    // --no-autostart always wins.
    assert!(!autostart_choice(true, true, true, true));
}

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

#[test]
fn a_running_lumaclip_is_asked_to_quit_only_if_it_understands_the_request() {
    let wait = Duration::from_secs(10);
    // One that understands: asked, and the request arrives in its message loop.
    let class = format!("LumaClipTestTrayNew{}", std::process::id());
    let (_hwnd, seen) = tray_stand_in(class.clone(), true);
    let wide = to_wide(&class);
    assert_eq!(
        request_graceful_quit(PCWSTR(wide.as_ptr())),
        Some(std::process::id()),
        "the process that owns the window is the one to wait for"
    );
    assert!(seen.recv_timeout(wait).unwrap(), "the request did not arrive");

    // An older one (the window, but not the property): not asked, nothing is posted.
    let class = format!("LumaClipTestTrayOld{}", std::process::id());
    let (hwnd, seen) = tray_stand_in(class.clone(), false);
    let wide = to_wide(&class);
    assert_eq!(request_graceful_quit(PCWSTR(wide.as_ptr())), None);
    unsafe {
        PostMessageW(HWND(hwnd as *mut c_void), WM_APP + 99, WPARAM(0), LPARAM(0)).unwrap();
    }
    assert!(!seen.recv_timeout(wait).unwrap(), "a request was posted to it");

    // None running at all.
    let wide = to_wide(&format!("LumaClipTestTrayNone{}", std::process::id()));
    assert_eq!(request_graceful_quit(PCWSTR(wide.as_ptr())), None);
}

#[test]
fn self_delete_command_names_no_path() {
    let cmd = self_delete_command(false, 600);
    assert!(cmd.starts_with("/V:ON /C for /L %i in (1,1,600) do @("), "{cmd}");
    assert!(cmd.contains(r#"del /F /Q "!LUMACLIP_REMOVE!" 2>nul"#), "{cmd}");
    assert!(cmd.ends_with(r#"if not exist "!LUMACLIP_REMOVE!" exit)"#), "{cmd}");
    let cmd = self_delete_command(true, 3);
    assert!(cmd.contains("(1,1,3) do @("), "{cmd}");
    assert!(
        cmd.ends_with(r#"if not exist "!LUMACLIP_REMOVE!" (rmdir "!LUMACLIP_REMOVE_DIR!" 2>nul & exit))"#),
        "{cmd}"
    );
    assert!(!cmd.contains("/S"), "the folder is never emptied: {cmd}");
}

/// Runs the real helper (`cmd`), on files in the temp folder.
#[test]
fn self_delete_removes_a_target_whose_path_cmd_would_rewrite() {
    let root = std::env::temp_dir().join(format!("lumaclip_selfdel_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    // Every character here is allowed in a Windows folder name and means something
    // to cmd: the loop variable, an environment variable, delayed expansion, command
    // separators, the brackets of the loop body, the escape character.
    let odd = root.join("odd %i %TEMP% !x! & (x86) ^ 100%");
    fs::create_dir_all(&odd).unwrap();
    let exe = odd.join("u %i.exe");
    fs::write(&exe, b"x").unwrap();
    fs::write(odd.join("other.txt"), b"x").unwrap();

    // The uninstaller's own file while other files remain: only that file goes.
    self_delete_helper(&exe, None, 5).status().unwrap();
    assert!(!exe.exists(), "the file was not removed");
    assert!(odd.join("other.txt").exists(), "nothing else was touched");

    // Only the uninstaller remains: it goes, then the empty folder, and nothing next
    // to that.
    fs::write(&exe, b"x").unwrap();
    fs::remove_file(odd.join("other.txt")).unwrap();
    fs::write(root.join("neighbour.txt"), b"x").unwrap();
    self_delete_helper(&exe, Some(&odd), 5).status().unwrap();
    assert!(!odd.exists(), "the folder was not removed");
    assert!(root.join("neighbour.txt").exists());
    let _ = fs::remove_dir_all(&root);
}

/// What the helper is for: the uninstaller's file cannot be deleted while it runs.
#[test]
fn self_delete_waits_for_a_file_that_is_in_use_and_spares_what_was_put_next_to_it() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = std::env::temp_dir().join(format!("lumaclip_selfwait_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let dir = root.join("LumaClip");
    fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("Uninstall LumaClip.exe");
    fs::write(&exe, b"x").unwrap();

    const FILE_SHARE_READ: u32 = 1; // no FILE_SHARE_DELETE, like a running program
    let running = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&exe)
        .unwrap();
    let mut helper = self_delete_helper(&exe, Some(&dir), 30).spawn().unwrap();
    // While the "uninstaller" still runs, LumaClip is installed into the folder again.
    std::thread::sleep(Duration::from_millis(2500));
    assert!(exe.exists(), "it cannot be deleted while it is in use");
    assert!(helper.try_wait().unwrap().is_none(), "the helper keeps trying");
    fs::write(dir.join("LumaClip.exe"), b"new install").unwrap();
    drop(running);

    helper.wait().unwrap();
    assert!(!exe.exists(), "deleted once it was no longer in use");
    assert_eq!(
        fs::read(dir.join("LumaClip.exe")).unwrap(),
        b"new install",
        "the folder is not empty, so it and its other files stay"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_install_folder_box_is_read_as_the_folder_that_will_be_used() {
    let root = std::env::temp_dir().join(format!("lumaclip_dirbox_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let games = root.join("My Games");
    fs::create_dir_all(&games).unwrap();
    fs::write(games.join("other.dll"), b"x").unwrap();

    // Spaces and the quotes of a path pasted from Explorer are dropped; a folder that
    // holds other things is shown with the subfolder it will get.
    let typed = format!("  \"{}\"  ", games.display());
    assert_eq!(install_dir_from_text(&typed), games.join("LumaClip"));
    // Reading the box again once it shows that folder changes nothing.
    let shown = install_dir_from_text(&typed).to_string_lossy().into_owned();
    assert_eq!(install_dir_from_text(&shown), games.join("LumaClip"));
    // A new folder is used as typed. Nothing typed stays nothing.
    assert_eq!(install_dir_from_text(&root.join("New").to_string_lossy()), root.join("New"));
    assert_eq!(install_dir_from_text("  \"\" "), PathBuf::new());
    assert_eq!(install_dir_from_text(""), PathBuf::new());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_parses_silent_and_custom_dir() {
    let opts = parse_cli_args([
        "LumaClipSetup.exe",
        "/S",
        "--dir",
        r"D:\Apps\LumaClip",
        "--no-autostart",
        "--no-launch",
        "--portable-test",
    ])
    .unwrap();
    assert!(opts.silent);
    assert!(!opts.uninstall);
    assert_eq!(opts.install_dir, Some(PathBuf::from(r"D:\Apps\LumaClip")));
    assert!(opts.no_autostart);
    assert!(opts.no_launch);
    assert!(opts.portable_test);
}

#[test]
fn cli_parses_uninstall_and_dir_equals() {
    let opts = parse_cli_args([
        "LumaClipUninstaller.exe",
        "--uninstall",
        "--silent",
        r"--dir=C:\Custom\LumaClip",
    ])
    .unwrap();
    assert!(opts.silent);
    assert!(opts.uninstall);
    assert_eq!(opts.install_dir, Some(PathBuf::from(r"C:\Custom\LumaClip")));
}

#[test]
fn cli_parses_help_and_rejects_missing_dir_arg() {
    let help = parse_cli_args(["LumaClipSetup.exe", "/?"]).unwrap();
    assert!(help.help);

    let err = parse_cli_args(["LumaClipSetup.exe", "--dir"]).unwrap_err();
    assert!(err.to_string().contains("Missing path"));
}

#[test]
fn default_install_dir_prefers_local_appdata() {
    let p = default_install_dir_from(
        Some(r"C:\Users\Tester\AppData\Local"),
        Some(r"C:\Users\Tester"),
    );
    assert_eq!(p, PathBuf::from(r"C:\Users\Tester\AppData\Local\LumaClip"));

    let fallback = default_install_dir_from(None, Some(r"C:\Users\Tester"));
    assert_eq!(
        fallback,
        PathBuf::from(r"C:\Users\Tester\AppData\Local\LumaClip")
    );
}

#[test]
fn install_paths_and_registry_strings_are_consistent() {
    let paths = InstallPaths::from_roots(
        PathBuf::from(r"C:\Apps\LumaClip"),
        Some(r"C:\Users\Tester"),
        Some(r"C:\Users\Tester\AppData\Roaming"),
    );
    assert_eq!(
        paths.app_exe,
        PathBuf::from(r"C:\Apps\LumaClip\LumaClip.exe")
    );
    assert_eq!(
        paths.ffmpeg_exe,
        PathBuf::from(r"C:\Apps\LumaClip\ffmpeg.exe")
    );
    assert_eq!(
        paths.ffprobe_exe,
        PathBuf::from(r"C:\Apps\LumaClip\ffprobe.exe")
    );
    assert_eq!(
        paths.uninstaller_exe,
        PathBuf::from(r"C:\Apps\LumaClip\LumaClipUninstaller.exe")
    );
    assert_eq!(
        paths.desktop_shortcut,
        Some(PathBuf::from(r"C:\Users\Tester\Desktop\LumaClip.lnk"))
    );
    assert_eq!(
        paths.start_menu_app_shortcut,
        Some(PathBuf::from(
            r"C:\Users\Tester\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\LumaClip\LumaClip.lnk"
        ))
    );
    assert_eq!(
        paths.start_menu_uninstall_shortcut,
        Some(PathBuf::from(
            r"C:\Users\Tester\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\LumaClip\Uninstall LumaClip.lnk"
        ))
    );

    assert_eq!(
        autostart_command_line(&paths.app_exe),
        r#""C:\Apps\LumaClip\LumaClip.exe" --minimized"#
    );
    assert_eq!(
        uninstall_command_line(&paths.uninstaller_exe),
        r#""C:\Apps\LumaClip\LumaClipUninstaller.exe" --uninstall"#
    );
    assert_eq!(
        quiet_uninstall_command_line(&paths.uninstaller_exe),
        r#""C:\Apps\LumaClip\LumaClipUninstaller.exe" --uninstall /S"#
    );

    let entry = build_uninstall_entry(&paths, 2_097_152);
    assert_eq!(entry.display_name, "LumaClip");
    // Taken from the crate version, so Settings > Apps shows the real release.
    assert_eq!(entry.display_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(entry.publisher, "LumaClip");
    assert_eq!(entry.install_location, r"C:\Apps\LumaClip");
    assert_eq!(entry.display_icon, r"C:\Apps\LumaClip\LumaClip.exe,0");
    assert_eq!(entry.estimated_size_kb, 2048);
}

#[test]
fn embedded_payloads_are_valid_pe_and_ico() {
    validate_embedded_payloads().expect("embedded icon payload must be valid");
}

#[test]
fn appended_deflate_bundle_roundtrips_and_writes_clean_uninstaller_stub() {
    use flate2::{write::DeflateEncoder, Compression};

    let tmp_dir = std::env::temp_dir().join(format!(
        "lumaclip_bundle_test_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).unwrap();

    let stub_bytes = b"MZ_STUB_HEADER_BYTES";
    let mut files: Vec<(&str, Vec<u8>)> = Vec::new();
    for name in ["LumaClip.exe", "ffmpeg.exe", "ffprobe.exe", "avcodec-62.dll"] {
        let mut data = b"MZ".to_vec();
        data.extend(vec![name.as_bytes()[0]; 1500]);
        files.push((name, data));
    }

    // Build minimal PKZIP with DEFLATE entries
    let mut zip = Vec::new();
    let mut cd = Vec::new();
    for (name, plain) in &files {
        let lfh_offset = zip.len() as u32;
        let crc = crc32fast::hash(plain);
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(plain).unwrap();
        let comp = enc.finish().unwrap();

        // Local File Header
        zip.extend_from_slice(b"PK\x03\x04");
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&8u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(plain.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name.as_bytes());
        zip.extend_from_slice(&comp);

        // Central Directory Header
        cd.extend_from_slice(b"PK\x01\x02");
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&8u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(plain.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&lfh_offset.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let cd_off = zip.len() as u32;
    let cd_sz = cd.len() as u32;
    zip.extend_from_slice(&cd);
    zip.extend_from_slice(b"PK\x05\x06");
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&(files.len() as u16).to_le_bytes());
    zip.extend_from_slice(&(files.len() as u16).to_le_bytes());
    zip.extend_from_slice(&cd_sz.to_le_bytes());
    zip.extend_from_slice(&cd_off.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());

    let pkg_path = tmp_dir.join("Setup.exe");
    let mut pkg = Vec::new();
    pkg.extend_from_slice(stub_bytes);
    pkg.extend_from_slice(&zip);
    pkg.extend_from_slice(&(stub_bytes.len() as u64).to_le_bytes());
    pkg.extend_from_slice(&(zip.len() as u64).to_le_bytes());
    pkg.extend_from_slice(BUNDLE_TRAILER_MAGIC);
    fs::write(&pkg_path, &pkg).unwrap();

    let parsed = parse_appended_bundle(&pkg_path).unwrap();
    assert_eq!(parsed.zip_offset, stub_bytes.len() as u64);
    assert_eq!(parsed.entries.len(), 4);

    for ((name, expected), entry) in files.iter().zip(parsed.entries.iter()) {
        let dest = tmp_dir.join(format!("out_{name}"));
        extract_bundle_entry(&pkg_path, parsed.zip_offset, entry, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), *expected);
    }

    let uninst = tmp_dir.join("Uninstaller.exe");
    write_uninstaller_stub(&pkg_path, parsed.zip_offset, &uninst).unwrap();
    assert_eq!(fs::read(&uninst).unwrap(), stub_bytes);

    let _ = fs::remove_dir_all(&tmp_dir);
}

#[test]
fn is_path_inside_dir_checks_directory_boundary() {
    assert!(is_path_inside_dir(
        Path::new(r"C:\Apps\LumaClip\LumaClipUninstaller.exe"),
        Path::new(r"C:\Apps\LumaClip")
    ));
    assert!(!is_path_inside_dir(
        Path::new(r"C:\Apps\LumaClipOther\LumaClipUninstaller.exe"),
        Path::new(r"C:\Apps\LumaClip")
    ));
}

#[test]
fn create_shortcut_creates_valid_lnk_in_temp_dir() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "lumaclip_lnk_test_{}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&tmp_dir);
    let lnk_path = tmp_dir.join("LumaClip.lnk");
    let self_exe = std::env::current_exe().unwrap();

    create_shortcut(
        &lnk_path,
        &self_exe,
        "--uninstall",
        &tmp_dir,
        "LumaClip Test Shortcut",
        &self_exe,
    )
    .expect("IShellLinkW shortcut creation must succeed");

    let bytes = fs::read(&lnk_path).expect("shortcut file must exist");
    assert!(bytes.len() > 76, "LNK file should contain shell link header");
    // Shell Link Header size = 0x0000004C (76)
    assert_eq!(&bytes[0..4], &[0x4C, 0x00, 0x00, 0x00]);

    let _ = fs::remove_dir_all(&tmp_dir);
}
