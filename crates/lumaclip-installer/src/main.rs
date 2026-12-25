#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bundle;
mod computer;
mod files;
mod folders;
mod install;
mod leftovers;
mod make_way;
mod registration;
mod running;
#[cfg(test)]
mod tests;
mod uninstall;
mod window;

use crate::bundle::parse_appended_bundle;
use crate::computer::{Computer, ThisComputer};
use crate::files::holds_lumaclip;
use crate::folders::{
    choose_install_dir, choose_uninstall_dir, default_install_dir, paths_refer_same_file,
    whole_path, UserFolders,
};
use crate::install::{perform_install, InstallConfig};
use crate::make_way::Silent;
use crate::uninstall::perform_uninstall;
use crate::window::{run_gui, Task};
use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::{
    SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MESSAGEBOX_STYLE,
};

const APP_NAME: &str = "LumaClip";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const APP_PUBLISHER: &str = "LumaClip";
/// What LumaClip is and which graphics cards it needs, for the window and the shortcuts.
const TAGLINE: &str = "Game recorder for NVIDIA RTX (AV1 on RTX 40/50, HEVC on RTX 20/30)";
const DAMAGED_DOWNLOAD: &str =
    "This download is incomplete or damaged. Please download LumaClipSetup.exe again.";
const APP_EXE_NAME: &str = "LumaClip.exe";
const FFMPEG_EXE_NAME: &str = "ffmpeg.exe";
const FFPROBE_EXE_NAME: &str = "ffprobe.exe";
const LEGACY_DAEMON_EXE_NAME: &str = "lumaclip-daemon.exe";
const LEGACY_STUDIO_EXE_NAME: &str = "lumaclip-studio.exe";
const UNINSTALLER_EXE_NAME: &str = "LumaClipUninstaller.exe";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct CliOptions {
    silent: bool,
    uninstall: bool,
    install_dir: Option<PathBuf>,
    /// `--autostart` or `--no-autostart`.
    autostart: Option<bool>,
    no_launch: bool,
    no_shortcuts: bool,
    portable_test: bool,
    help: bool,
}

/// The uninstaller is this same program without the payload. Started without `--uninstall`
/// (double-clicked in the install folder) it used to open as "Install LumaClip" aimed at
/// the live installation.
///
/// "No payload" alone must never be enough: a truncated or re-signed `LumaClipSetup.exe` has
/// no readable payload either, and it has to fail as a damaged installer, not remove the
/// user's installation. So the program must also be the uninstaller by name or sit in the
/// registered install folder, and a silent run is never redirected (scripts pass
/// `--uninstall` themselves).
fn forced_uninstall_mode(
    exe_name: &str,
    has_payload: bool,
    runs_from_install_dir: bool,
    silent: bool,
) -> bool {
    !silent
        && !has_payload
        && (exe_name.eq_ignore_ascii_case(UNINSTALLER_EXE_NAME) || runs_from_install_dir)
}

/// Whether LumaClip starts with Windows after this run, unless the user changes the tick. An
/// update keeps what is set now (LumaClip's own switch writes the same registry value). A
/// first install leaves it off, as LumaClip's settings do.
fn autostart_choice(asked: Option<bool>, existing_install: bool, currently_enabled: bool) -> bool {
    asked.unwrap_or(existing_install && currently_enabled)
}

/// What an install does unless the user changes it in the window. A silent run does the same.
fn plan_install(
    opts: &CliOptions,
    registered_dir: Option<PathBuf>,
    starts_with_windows: bool,
    usual_dir: PathBuf,
) -> InstallConfig {
    InstallConfig {
        create_desktop_shortcut: !opts.no_shortcuts,
        create_start_menu_shortcuts: !opts.no_shortcuts,
        autostart_app: autostart_choice(opts.autostart, registered_dir.is_some(), starts_with_windows),
        launch_app: !opts.no_launch,
        portable_test: opts.portable_test,
        install_dir: choose_install_dir(opts.install_dir.clone(), registered_dir, usual_dir),
    }
}

fn parse_cli_args<I, S>(args: I) -> Result<CliOptions>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut opts = CliOptions::default();
    let mut iter = args.into_iter().skip(1);
    while let Some(arg) = iter.next() {
        let a = arg.as_ref();
        if a.eq_ignore_ascii_case("/S")
            || a.eq_ignore_ascii_case("--silent")
            || a.eq_ignore_ascii_case("-s")
        {
            opts.silent = true;
        } else if a.eq_ignore_ascii_case("--uninstall")
            || a.eq_ignore_ascii_case("/uninstall")
            || a.eq_ignore_ascii_case("-u")
        {
            opts.uninstall = true;
        } else if a.eq_ignore_ascii_case("--autostart") {
            opts.autostart = Some(true);
        } else if a.eq_ignore_ascii_case("--no-autostart") {
            opts.autostart = Some(false);
        } else if a.eq_ignore_ascii_case("--no-launch") {
            opts.no_launch = true;
        } else if a.eq_ignore_ascii_case("--no-shortcuts") {
            opts.no_shortcuts = true;
        } else if a.eq_ignore_ascii_case("--portable-test") {
            opts.portable_test = true;
        } else if a == "/?" || a == "-?" || a.eq_ignore_ascii_case("--help") || a == "-h" {
            opts.help = true;
        } else if a.eq_ignore_ascii_case("--dir") {
            let val = iter
                .next()
                .ok_or_else(|| anyhow!("Missing path argument after --dir"))?;
            let trimmed = val.as_ref().trim();
            if trimmed.is_empty() {
                bail!("--dir path cannot be empty");
            }
            opts.install_dir = Some(whole_path(Path::new(trimmed))?);
        } else if let Some(rest) = a
            .strip_prefix("--dir=")
            .or_else(|| a.strip_prefix("--DIR="))
        {
            let trimmed = rest.trim();
            if trimmed.is_empty() {
                bail!("--dir= path cannot be empty");
            }
            opts.install_dir = Some(whole_path(Path::new(trimmed))?);
        } else {
            bail!("Unknown installer argument: {a}");
        }
    }
    Ok(opts)
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn show_message_box(hwnd: Option<HWND>, title: &str, msg: &str, flags: u32) {
    let w_title = to_wide(title);
    let w_msg = to_wide(msg);
    unsafe {
        MessageBoxW(
            hwnd.unwrap_or_default(),
            PCWSTR(w_msg.as_ptr()),
            PCWSTR(w_title.as_ptr()),
            MESSAGEBOX_STYLE(flags),
        );
    }
}

struct ComApartmentGuard(bool);

impl ComApartmentGuard {
    fn new() -> Result<Self> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if hr.is_ok() {
                Ok(Self(true))
            } else {
                // RPC_E_CHANGED_MODE (0x80010106) means COM is already initialized on this thread.
                Ok(Self(false))
            }
        }
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct OwnedMutex(HANDLE);

impl OwnedMutex {
    /// `Err(())` when another Setup or uninstaller is already running. `Ok(None)` when the
    /// mutex could not be created at all: that must not block setup.
    fn acquire_single_instance(name: PCWSTR) -> std::result::Result<Option<Self>, ()> {
        unsafe {
            match CreateMutexW(None, false, name) {
                Ok(handle) => {
                    if GetLastError() == ERROR_ALREADY_EXISTS {
                        let _ = CloseHandle(handle);
                        Err(())
                    } else {
                        Ok(Some(Self(handle)))
                    }
                }
                Err(_) => Ok(None),
            }
        }
    }
}

impl Drop for OwnedMutex {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// LumaClip's tray window, the message that asks it to quit, the window property by which a
/// LumaClip that understands the message is recognised, and the one that holds how many
/// exports and posts are waiting or running. The same names are in the app (`tray.rs`); a test
/// there compares them.
const TRAY_WINDOW_CLASS: PCWSTR = w!("LumaClipUnifiedTrayWindow");
const QUIT_MSG_NAME: PCWSTR = w!("LumaClipQuit");
const ACCEPTS_QUIT_PROP: PCWSTR = w!("LumaClipAcceptsQuit");
const UNFINISHED_JOBS_PROP: PCWSTR = w!("LumaClip.UnfinishedJobs");

const USAGE: &str = "LumaClipSetup.exe [options]

  /S, --silent       Install or uninstall without a window
  --dir <path>       The folder for LumaClip, with its drive (D:\\LumaClip)
  --autostart        Start LumaClip with Windows
  --no-autostart     Do not start LumaClip with Windows
  --no-launch        Do not start LumaClip when setup is done
  --no-shortcuts     No shortcuts on the desktop and in the Start menu
  --uninstall        Remove LumaClip

Without these options an update keeps the folder and \"start with Windows\" as they are.";

/// Says it in a window, or on the error output when nobody is there to close a window.
fn report(silent: bool, text: &str, flags: u32) {
    if silent {
        eprintln!("LumaClip Setup: {text}");
    } else {
        show_message_box(None, "LumaClip Setup", text, MB_OK.0 | flags);
    }
}

fn main() {
    unsafe {
        // Before anything else: setup mostly runs in the Downloads folder, and a library that
        // lies next to it must not be loaded as a part of it.
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }

    let opts = match parse_cli_args(std::env::args()) {
        Ok(o) => o,
        Err(e) => {
            let silent = std::env::args().any(|a| a.eq_ignore_ascii_case("/S") || a == "--silent");
            report(silent, &format!("{e}\n\n{USAGE}"), MB_ICONERROR.0);
            std::process::exit(2);
        }
    };

    if opts.help {
        report(opts.silent, USAGE, MB_ICONINFORMATION.0);
        return;
    }

    // Two instances would delete each other's freshly written files.
    let Ok(_installer_mutex) =
        OwnedMutex::acquire_single_instance(w!("Local\\LumaClipInstallerMutex"))
    else {
        report(opts.silent, "LumaClip Setup is already running.", MB_ICONINFORMATION.0);
        std::process::exit(3);
    };

    if let Err(e) = run(&opts) {
        report(opts.silent, &format!("{e:#}"), MB_ICONERROR.0);
        std::process::exit(1);
    }
}

fn run(opts: &CliOptions) -> Result<()> {
    let computer = ThisComputer;
    let user = UserFolders::resolve();
    let own_exe = std::env::current_exe().context("Setup could not find its own file")?;
    let own_dir = own_exe.parent().unwrap_or(Path::new("")).to_path_buf();
    let exe_name = own_exe.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let registered_dir = computer.registered_dir();
    let bundle = parse_appended_bundle(&own_exe).ok();

    let runs_from_install_dir =
        registered_dir.as_ref().is_some_and(|dir| paths_refer_same_file(&own_dir, dir));
    let uninstall = opts.uninstall
        || forced_uninstall_mode(exe_name, bundle.is_some(), runs_from_install_dir, opts.silent);

    if uninstall {
        let is_uninstaller = exe_name.eq_ignore_ascii_case(UNINSTALLER_EXE_NAME);
        let dir = choose_uninstall_dir(
            opts.install_dir.clone(),
            Some(own_dir).filter(|_| is_uninstaller),
            registered_dir,
            default_install_dir(),
        );
        let Some(dir) = dir else {
            match &opts.install_dir {
                Some(asked) => bail!("LumaClip was not found in {}. Nothing was removed.", asked.display()),
                None => bail!("LumaClip was not found on this PC. Nothing was removed."),
            }
        };
        if opts.silent {
            return perform_uninstall(&dir, Some(&own_exe), &user, &computer, &mut Silent).map(|_| ());
        }
        return run_gui(Task::Uninstall { dir }, own_exe, user);
    }

    let Some(bundle) = bundle else { bail!(DAMAGED_DOWNLOAD) };
    let starts_with_windows = !computer.autostart().is_empty();
    let is_update = registered_dir.as_ref().is_some_and(|dir| holds_lumaclip(dir));
    let cfg = plan_install(opts, registered_dir, starts_with_windows, default_install_dir());
    if opts.silent {
        return perform_install(&cfg, &own_exe, &user, &computer, &mut Silent).map(|_| ());
    }
    let bytes = bundle.entries.iter().map(|e| e.uncomp_size).sum();
    run_gui(Task::Install { cfg, is_update, bytes }, own_exe, user)
}
