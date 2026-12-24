#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bundle;
mod folders;
mod install;
mod registration;
mod running;
#[cfg(test)]
mod tests;
mod uninstall;
mod window;

use crate::bundle::parse_appended_bundle;
use crate::folders::{default_install_dir, paths_refer_same_file, resolve_uninstall_target_dir};
use crate::install::{perform_install, InstallConfig};
use crate::registration::{autostart_is_registered, read_uninstall_install_location};
use crate::uninstall::perform_uninstall;
use crate::window::{run_gui, validate_embedded_payloads};
use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK,
};

const APP_NAME: &str = "LumaClip";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const APP_PUBLISHER: &str = "LumaClip";
const APP_EXE_NAME: &str = "LumaClip.exe";
const FFMPEG_EXE_NAME: &str = "ffmpeg.exe";
const FFPROBE_EXE_NAME: &str = "ffprobe.exe";
const LEGACY_DAEMON_EXE_NAME: &str = "lumaclip-daemon.exe";
const LEGACY_STUDIO_EXE_NAME: &str = "lumaclip-studio.exe";
const UNINSTALLER_EXE_NAME: &str = "LumaClipUninstaller.exe";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CliOptions {
    pub silent: bool,
    pub uninstall: bool,
    pub install_dir: Option<PathBuf>,
    pub no_autostart: bool,
    pub no_launch: bool,
    pub no_shortcuts: bool,
    pub portable_test: bool,
    pub help: bool,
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

/// Whether "start with Windows" should be on for this run. An upgrade keeps what the user
/// has now (the app's own Settings switch writes the same registry value); only a first
/// install uses the installer's default.
fn autostart_choice(
    explicitly_disabled: bool,
    existing_install: bool,
    currently_enabled: bool,
    first_install_default: bool,
) -> bool {
    if explicitly_disabled {
        false
    } else if existing_install {
        currently_enabled
    } else {
        first_install_default
    }
}

pub fn parse_cli_args<I, S>(args: I) -> Result<CliOptions>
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
        } else if a.eq_ignore_ascii_case("--no-autostart") {
            opts.no_autostart = true;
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
            opts.install_dir = Some(PathBuf::from(trimmed));
        } else if let Some(rest) = a
            .strip_prefix("--dir=")
            .or_else(|| a.strip_prefix("--DIR="))
        {
            let trimmed = rest.trim();
            if trimmed.is_empty() {
                bail!("--dir= path cannot be empty");
            }
            opts.install_dir = Some(PathBuf::from(trimmed));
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
            windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE(flags),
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

/// LumaClip's tray window, the message that asks it to quit, and the window property by
/// which a LumaClip that understands the message is recognised. The same three names are
/// in the app (`tray.rs`); a test there compares them.
const TRAY_WINDOW_CLASS: PCWSTR = w!("LumaClipUnifiedTrayWindow");
const QUIT_MSG_NAME: PCWSTR = w!("LumaClipQuit");
const ACCEPTS_QUIT_PROP: PCWSTR = w!("LumaClipAcceptsQuit");

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let opts = match parse_cli_args(std::env::args()) {
        Ok(o) => o,
        Err(e) => {
            show_message_box(
                None,
                "LumaClip Setup",
                &format!("Invalid command line option:\n{e}\n\nSupported flags:\n  /S, --silent\n  --dir <path>\n  --no-autostart\n  --no-launch\n  --uninstall"),
                MB_OK.0 | MB_ICONERROR.0,
            );
            std::process::exit(2);
        }
    };

    if opts.help {
        if !opts.silent {
            show_message_box(
                None,
                "LumaClip Setup — CLI Usage",
                "LumaClipSetup.exe [options]\n\n  /S, --silent       Non-interactive silent install/uninstall\n  --dir <path>       Custom installation directory\n  --no-autostart     Do not start LumaClip minimized in tray at Windows logon\n  --no-launch        Do not launch LumaClip after install\n  --no-shortcuts     Skip Desktop & Start Menu shortcuts\n  --uninstall        Uninstall LumaClip",
                MB_OK.0 | MB_ICONINFORMATION.0,
            );
        }
        return;
    }

    // Two instances would delete each other's freshly written files.
    let Ok(_installer_mutex) =
        OwnedMutex::acquire_single_instance(w!("Local\\LumaClipInstallerMutex"))
    else {
        if !opts.silent {
            show_message_box(
                None,
                "LumaClip Setup",
                "LumaClip Setup is already running.",
                MB_OK.0 | MB_ICONINFORMATION.0,
            );
        }
        std::process::exit(3);
    };

    let mut opts = opts;
    if !opts.uninstall {
        let exe = std::env::current_exe().ok();
        let exe_name = exe
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let has_payload = exe.as_deref().is_some_and(|p| parse_appended_bundle(p).is_ok());
        let runs_from_install_dir = exe
            .as_deref()
            .and_then(Path::parent)
            .zip(read_uninstall_install_location())
            .is_some_and(|(exe_dir, installed)| paths_refer_same_file(exe_dir, &installed));
        if forced_uninstall_mode(&exe_name, has_payload, runs_from_install_dir, opts.silent) {
            opts.uninstall = true;
        }
    }
    let existing_install = read_uninstall_install_location().is_some();

    if opts.silent {
        let res = if opts.uninstall {
            let dir = resolve_uninstall_target_dir(opts.install_dir.clone());
            perform_uninstall(&dir, |_, _| {})
        } else {
            let cfg = InstallConfig {
                install_dir: opts.install_dir.clone().unwrap_or_else(default_install_dir),
                create_desktop_shortcut: !opts.no_shortcuts,
                create_start_menu_shortcuts: !opts.no_shortcuts,
                autostart_app: autostart_choice(
                    opts.no_autostart,
                    existing_install,
                    autostart_is_registered(),
                    true,
                ),
                launch_app: !opts.no_launch,
                portable_test: opts.portable_test,
            };
            perform_install(&cfg, |_, _| {}).map(|_| ())
        };
        if let Err(e) = res {
            eprintln!("LumaClipSetup error: {e:#}");
            std::process::exit(1);
        }
        return;
    }

    if let Err(e) = validate_embedded_payloads() {
        show_message_box(
            None,
            "LumaClip Setup Error",
            &format!("{e:#}"),
            MB_OK.0 | MB_ICONERROR.0,
        );
        std::process::exit(1);
    }

    if let Err(e) = run_gui(&opts) {
        show_message_box(
            None,
            "LumaClip Setup Error",
            &format!("{e:#}"),
            MB_OK.0 | MB_ICONERROR.0,
        );
        std::process::exit(1);
    }
}
