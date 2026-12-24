//! What every command shares: the paths, the recorder, the catalogue, and the checks on what the window sends.

use crate::*;

pub(crate) struct StudioState {
    pub(crate) paths: LumaClipPaths,
    /// `http://127.0.0.1:<port>/<token>` of the local media server.
    pub(crate) media_base: String,
    pub(crate) recorder: Arc<RecorderHandle>,
    pub(crate) db: Arc<Mutex<ClipCatalog>>,
    pub(crate) last_reconcile_ms: Arc<AtomicU64>,
    pub(crate) active_export_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pub(crate) active_upload_abort: tokio::sync::Mutex<Option<tokio::task::AbortHandle>>,
    pub(crate) jobs: Arc<jobs::Jobs>,
    /// The clip in the editor.
    pub(crate) open_clip: Mutex<Option<ClipHold>>,
}

pub(crate) fn open_url_shell(url: &str) -> anyhow::Result<()> {
    let wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let res = ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
        if (res.0 as isize) <= 32 {
            anyhow::bail!("ShellExecuteW failed with code {}", res.0 as isize);
        }
    }
    Ok(())
}

pub(crate) fn validate_safe_id(id: &str, label: &str) -> Result<(), String> {
    if !is_safe_id(id) {
        return Err(format!("Invalid {label}"));
    }
    Ok(())
}

pub(crate) fn validate_output_filename(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 160 {
        return Err("Invalid output filename".into());
    }
    let p = Path::new(trimmed);
    let mut comps = p.components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => return Err("Output filename must not contain path separators".into()),
    }
    if !trimmed.to_ascii_lowercase().ends_with(".mp4") {
        return Err("Output filename must end with .mp4".into());
    }
    Ok(trimmed.to_string())
}

pub(crate) fn validate_allowed_file_path(
    file_path: &str,
    clip: Option<&ClipRecord>,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
) -> Result<PathBuf, String> {
    let raw = Path::new(file_path);
    let canonical = std::fs::canonicalize(raw)
        .map_err(|e| format!("File path does not exist ({file_path}): {e}"))?;
    if !canonical.is_file() {
        return Err("Target path is not a file".into());
    }

    let mut allowed_roots: Vec<PathBuf> = Vec::new();
    for base in [&cfg.buffer.clips_dir, &paths.default_clips_dir] {
        // Only the LumaClip folders inside the configured location: the location itself can
        // be a whole drive ("F:\\") and must not make every file on it shareable.
        let layout = resolve_storage_layout(base);
        for sub in [&layout.root, &layout.clips_dir, &layout.exports_dir] {
            if let Ok(p) = std::fs::canonicalize(sub) {
                allowed_roots.push(p);
            }
        }
    }
    if let Some(c) = clip {
        if let Some(parent) = c.file_path.parent() {
            if let Ok(p) = std::fs::canonicalize(parent) {
                allowed_roots.push(p);
            }
        }
    }

    if allowed_roots.iter().any(|root| canonical.starts_with(root)) {
        Ok(canonical)
    } else {
        Err("Access denied: file path is outside allowed LumaClip clips folders".into())
    }
}

/// `dir\name.mp4`, or `dir\name (2).mp4`, `(3)`... when that file already exists, so a second
/// export of the same clip never silently replaces the first.
pub(crate) fn unique_export_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let as_path = Path::new(file_name);
    let stem = as_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_name.to_string());
    let ext = as_path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (2..10_000u32)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap_or(candidate)
}

pub(crate) fn load_config_for(paths: &LumaClipPaths) -> Result<AppConfig, String> {
    AppConfig::load_or_create(&paths.config_file, paths.default_clips_dir.clone())
        .map_err(|e| format!("{e:#}"))
}
