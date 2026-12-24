//! Commands for the settings, the first start and the folders and programs they name.

use crate::*;
use lumaclip_daemon::game_detect::programs_with_windows;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct FfmpegStatus {
    pub(crate) found: bool,
    pub(crate) path: Option<String>,
    pub(crate) version: Option<String>,
}

#[tauri::command]
pub(crate) async fn get_config(state: State<'_, StudioState>) -> Result<AppConfig, String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || load_config_for(&paths))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn update_config(state: State<'_, StudioState>, config: AppConfig) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    let autostart = config.start_with_windows;
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        rec.update_config(config).map_err(|e| format!("{e:#}"))?;
        match set_autostart_registry(autostart) {
            Err(e) if read_autostart().on != autostart => Err(format!(
                "Everything is saved, but Windows did not take the change to \"Start with Windows\": {e}"
            )),
            _ => Ok(()),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Remembers that the first-run wizard was seen, without touching any other setting (a
/// whole-config write from the wizard's close button would also rewrite autostart).
#[tauri::command]
pub(crate) async fn mark_onboarding_completed(state: State<'_, StudioState>) -> Result<(), String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || {
        rec.mark_onboarding_completed()
            .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Keeps the Export tab's choices for the next time the editor opens, without touching any
/// other setting. Returns what was written.
#[tauri::command]
pub(crate) async fn remember_export_choices(
    state: State<'_, StudioState>,
    choices: OutputOptions,
) -> Result<OutputOptions, String> {
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || {
        rec.remember_export_choices(choices)
            .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn get_system_hardware() -> Result<HardwareCapabilities, String> {
    tokio::task::spawn_blocking(probe_system_hardware)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn list_audio_input_devices() -> Result<Vec<AudioDeviceInfo>, String> {
    tokio::task::spawn_blocking(list_input_devices)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

pub(crate) async fn pick_native_path(pick_folder: bool, title: String) -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(move || -> Result<Option<String>, String> {
        unsafe {
            let com_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let should_uninit = com_hr.is_ok();
            let result = (|| -> Result<Option<String>, String> {
                let dialog: IFileOpenDialog =
                    CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
                        .map_err(|e| format!("Failed to open dialog: {e}"))?;
                let opts = dialog
                    .GetOptions()
                    .map_err(|e| format!("Failed to read dialog options: {e}"))?;
                let flags = if pick_folder {
                    opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST
                } else {
                    opts | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST
                };
                dialog
                    .SetOptions(flags)
                    .map_err(|e| format!("Failed to set dialog options: {e}"))?;
                if !pick_folder {
                    let programs = COMDLG_FILTERSPEC { pszName: w!("Programs"), pszSpec: w!("*.exe") };
                    dialog
                        .SetFileTypes(&[programs])
                        .map_err(|e| format!("Failed to set dialog file types: {e}"))?;
                }
                let wide_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
                dialog
                    .SetTitle(PCWSTR(wide_title.as_ptr()))
                    .map_err(|e| format!("Failed to set dialog title: {e}"))?;

                match dialog.Show(None) {
                    Ok(()) => {
                        let item = dialog
                            .GetResult()
                            .map_err(|e| format!("Failed to get selected path: {e}"))?;
                        let pwstr = item
                            .GetDisplayName(SIGDN_FILESYSPATH)
                            .map_err(|e| format!("Failed to read selected path: {e}"))?;
                        let path = pwstr.to_string().map_err(|e| e.to_string())?;
                        CoTaskMemFree(Some(pwstr.0 as *const _));
                        Ok(Some(path))
                    }
                    Err(_) => Ok(None),
                }
            })();
            if should_uninit {
                CoUninitialize();
            }
            result
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn pick_clips_folder() -> Result<Option<String>, String> {
    pick_native_path(true, "Select LumaClip Clips Output Folder".into()).await
}

#[tauri::command]
pub(crate) async fn pick_folder(title: Option<String>) -> Result<Option<String>, String> {
    pick_native_path(true, title.unwrap_or_else(|| "Select Folder".into())).await
}

/// A program with a window, to pick from.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct RunningProgram {
    pub(crate) name: String,
    pub(crate) path: String,
}

#[tauri::command]
pub(crate) async fn list_running_programs() -> Result<Vec<RunningProgram>, String> {
    let programs = tokio::task::spawn_blocking(programs_with_windows)
        .await
        .map_err(|e| e.to_string())?;
    Ok(programs
        .into_iter()
        .map(|p| RunningProgram { name: p.name, path: p.path })
        .collect())
}

#[tauri::command]
pub(crate) async fn pick_program() -> Result<Option<String>, String> {
    pick_native_path(false, "Choose a program".into()).await
}

#[tauri::command]
pub(crate) async fn pick_ffmpeg_binary() -> Result<Option<String>, String> {
    pick_native_path(false, "Select ffmpeg.exe".into()).await
}

#[tauri::command]
pub(crate) async fn check_ffmpeg_status(
    state: State<'_, StudioState>,
    override_path: Option<String>,
) -> Result<FfmpegStatus, String> {
    let paths = state.paths.clone();
    let cfg_override = if override_path.is_some() {
        override_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    } else {
        load_config_for(&paths)
            .ok()
            .and_then(|c| c.ffmpeg_path)
    };
    tokio::task::spawn_blocking(move || {
        let (found, path, version) = probe_ffmpeg_status(cfg_override.as_deref());
        FfmpegStatus {
            found,
            path: path.map(|p| p.to_string_lossy().into_owned()),
            version,
        }
    })
    .await
    .map_err(|e| e.to_string())
}

/// `\\?\C:\x` -> `C:\x` and `\\?\UNC\server\share\x` -> `\\server\share\x`: the form
/// Windows reports for a running program, which is what list entries are compared with.
pub(crate) fn strip_verbatim_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

/// What a program path typed into Settings should be stored as.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TypedProgramPath {
    /// The real location of the file: drive substitutions, mapped drives, junctions, links
    /// and 8.3 short names resolved.
    Resolved(String),
    /// The drive or share is there but the file is not. Storing it would make an entry
    /// that silently never matches.
    Missing,
    /// It exists but is a folder.
    NotAFile,
    /// It could not be checked: no access, or the drive or share is not connected right now
    /// (an unplugged games drive, a NAS that is off, a mapped drive this session does not
    /// have). The path may well be right, so what was typed is kept.
    Unchecked,
}

pub(crate) fn resolve_typed_program_path(typed: &Path) -> TypedProgramPath {
    match std::fs::canonicalize(typed) {
        Ok(real) if real.is_dir() => TypedProgramPath::NotAFile,
        Ok(real) => TypedProgramPath::Resolved(strip_verbatim_prefix(&real.to_string_lossy())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // "Not found" is also what an absent drive or share answers.
            let root_is_there = typed.ancestors().last().is_some_and(Path::exists);
            if root_is_there {
                TypedProgramPath::Missing
            } else {
                TypedProgramPath::Unchecked
            }
        }
        Err(_) => TypedProgramPath::Unchecked,
    }
}

/// Turns a full program path typed into "Always Treat as a Game" into the path Windows will
/// report when that program runs. A list entry is compared with that reported path, so
/// `Z:\Games\x.exe` on a mapped or SUBST drive, a path through a junction or an 8.3 short
/// name would otherwise never match, without any sign of it.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ResolvedProgramPath {
    pub(crate) path: String,
    /// `false` when the file could not be looked at and `path` is what was typed.
    pub(crate) verified: bool,
}

#[tauri::command]
pub(crate) async fn resolve_program_path(path: String) -> Result<ResolvedProgramPath, String> {
    tokio::task::spawn_blocking(move || -> Result<ResolvedProgramPath, String> {
        let typed = Path::new(path.trim());
        if !typed.is_absolute() {
            return Err("Enter the full path of the program, or just its file name.".into());
        }
        match resolve_typed_program_path(typed) {
            TypedProgramPath::Resolved(real) => Ok(ResolvedProgramPath {
                path: real,
                verified: true,
            }),
            TypedProgramPath::Unchecked => Ok(ResolvedProgramPath {
                path: path.trim().to_string(),
                verified: false,
            }),
            TypedProgramPath::Missing => Err(format!(
                "No program was found at {}. Check the path, or enter just the file name (for example Game.exe) to match it in any folder.",
                typed.display()
            )),
            TypedProgramPath::NotAFile => Err(format!(
                "{} is a folder. Enter the path of the game's .exe file.",
                typed.display()
            )),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn export_diagnostics_zip(state: State<'_, StudioState>) -> Result<String, String> {
    let paths = state.paths.clone();
    let rec = Arc::clone(&state.recorder);
    tokio::task::spawn_blocking(move || -> Result<String, String> {
        let cfg = load_config_for(&paths)?;
        let tel = rec.telemetry_snapshot();
        let zip_path = diagnostics::create_sanitized_diagnostics_zip(&paths, &cfg, &tel)
            .map_err(|e| format!("{e:#}"))?;
        let select_arg = format!("/select,\"{}\"", zip_path.display());
        let wide_exe: Vec<u16> = "explorer.exe".encode_utf16().chain(std::iter::once(0)).collect();
        let wide_arg: Vec<u16> = select_arg.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(wide_exe.as_ptr()),
                PCWSTR(wide_arg.as_ptr()),
                None,
                SW_SHOWNORMAL,
            );
        }
        Ok(zip_path.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}
