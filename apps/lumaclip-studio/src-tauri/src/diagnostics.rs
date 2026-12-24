use crate::log_file;
use anyhow::{Context, Result};
use flate2::{write::DeflateEncoder, Compression};
use lumaclip_capture::{probe_system_hardware, HardwareCapabilities};
use lumaclip_core::{chrono::Utc, AppConfig, DaemonTelemetry, LumaClipPaths};
use lumaclip_export::probe_ffmpeg_status;
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use windows::core::w;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
};

#[derive(Debug, Serialize)]
struct WindowsOsInfo {
    product_name: Option<String>,
    display_version: Option<String>,
    current_build: Option<String>,
}

#[derive(Debug, Serialize)]
struct FfmpegDiagInfo {
    found: bool,
    path: Option<String>,
    version: Option<String>,
}

#[derive(Debug, Serialize)]
struct SystemDiagnostics {
    app_version: &'static str,
    generated_at_utc: String,
    windows: WindowsOsInfo,
    hardware: Option<HardwareCapabilities>,
    hardware_error: Option<String>,
    ffmpeg: FfmpegDiagInfo,
}

fn read_hklm_string(subkey: windows::core::PCWSTR, value_name: windows::core::PCWSTR) -> Option<String> {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey, 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut buf = [0u8; 512];
        let mut size = buf.len() as u32;
        let ok = RegQueryValueExW(
            hkey,
            value_name,
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok || size < 2 {
            return None;
        }
        let u16_len = (size as usize) / 2;
        let mut wide: Vec<u16> = buf[..u16_len * 2]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        while wide.last() == Some(&0) {
            wide.pop();
        }
        let s = String::from_utf16_lossy(&wide).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

fn query_windows_os_info() -> WindowsOsInfo {
    const NT_CV: windows::core::PCWSTR = w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    WindowsOsInfo {
        product_name: read_hklm_string(NT_CV, w!("ProductName")),
        display_version: read_hklm_string(NT_CV, w!("DisplayVersion")),
        current_build: read_hklm_string(NT_CV, w!("CurrentBuildNumber")),
    }
}

/// Scrubs Windows user profile paths (`C:\Users\<name>`, JSON-escaped `C:\\Users\\<name>`,
/// or `%USERPROFILE%`) so exports never leak usernames.
pub fn redact_user_paths(input: &str, userprofile: Option<&str>, username: Option<&str>) -> String {
    let mut out = input.to_string();
    if let Some(up) = userprofile.filter(|s| !s.trim().is_empty()) {
        let trimmed = up.trim().trim_end_matches(['\\', '/']);
        let forward = trimmed.replace('\\', "/");
        let json_escaped = trimmed.replace('\\', "\\\\");
        out = replace_case_insensitive(&out, &json_escaped, "%USERPROFILE%");
        out = replace_case_insensitive(&out, trimmed, "%USERPROFILE%");
        out = replace_case_insensitive(&out, &forward, "%USERPROFILE%");
    }
    if let Some(user) = username.filter(|s| !s.trim().is_empty()) {
        let u = user.trim();
        for pat in [
            format!(r"C:\\Users\\{u}"),
            format!(r"C:\Users\{u}"),
            format!("C:/Users/{u}"),
        ] {
            out = replace_case_insensitive(&out, &pat, "%USERPROFILE%");
        }
    }
    // Also scrub any generic `C:\Users\<segment>` or JSON-escaped `C:\\Users\\<segment>` occurrences
    redact_generic_users_prefix(&out)
}

fn replace_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return haystack.to_string();
    }
    let h_lower = haystack.to_ascii_lowercase();
    let n_lower = needle.to_ascii_lowercase();
    let mut result = String::with_capacity(haystack.len());
    let mut idx = 0usize;
    while let Some(pos) = h_lower[idx..].find(&n_lower) {
        let abs = idx + pos;
        result.push_str(&haystack[idx..abs]);
        result.push_str(replacement);
        idx = abs + needle.len();
    }
    result.push_str(&haystack[idx..]);
    result
}

fn redact_generic_users_prefix(input: &str) -> String {
    let mut out = input.to_string();
    for prefix in [r":\\Users\\", r":\Users\", ":/Users/"] {
        let needle = prefix.to_ascii_lowercase();
        let mut search_from = 0usize;
        loop {
            let lower = out.to_ascii_lowercase();
            let Some(rel) = lower[search_from..].find(&needle) else {
                break;
            };
            let pos = search_from + rel;
            let user_start = pos + prefix.len();
            if pos < 1 {
                search_from = user_start;
                continue;
            }
            let drive_start = pos - 1;
            let rest = &out[user_start..];
            // A profile name may contain spaces: it ends at the next separator or quote.
            let user_len = rest
                .find(['\\', '/', '"', '\'', '\r', '\n'])
                .unwrap_or(rest.len());
            let user_seg = &out[user_start..user_start + user_len];
            if user_len == 0
                || user_seg.eq_ignore_ascii_case("Public")
                || user_seg.eq_ignore_ascii_case("Default")
            {
                // Not a personal profile: keep scanning instead of giving up on the rest.
                search_from = user_start;
                continue;
            }
            let mut next = String::with_capacity(out.len());
            next.push_str(&out[..drive_start]);
            next.push_str("%USERPROFILE%");
            next.push_str(&out[user_start + user_len..]);
            search_from = drive_start + "%USERPROFILE%".len();
            out = next;
        }
    }
    out
}

/// Keeps only the drive of a path the user chose outside their profile (`D:\<redacted>`):
/// folder and server names can identify people and are not needed for support.
fn redact_custom_path(path: &Path, userprofile: Option<&str>) -> PathBuf {
    let text = path.to_string_lossy();
    let in_profile = userprofile
        .map(|up| up.trim().trim_end_matches(['\\', '/']))
        .filter(|up| !up.is_empty())
        .is_some_and(|up| text.to_ascii_lowercase().starts_with(&up.to_ascii_lowercase()));
    if in_profile {
        return path.to_path_buf(); // becomes %USERPROFILE%\... in the path scrub below
    }
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        PathBuf::from(format!("{}:\\<redacted>", bytes[0] as char))
    } else {
        PathBuf::from("<redacted network or relative path>")
    }
}

fn redact_list(items: &mut Vec<String>) {
    if !items.is_empty() {
        *items = vec![format!("[{} entries redacted]", items.len())];
    }
}

/// Removes window titles and file locations from log text. Titles can be anything the user
/// had open (including windows the Privacy Guard exists to hide), and saved-clip file names
/// are derived from them. Run this after the profile-path scrub.
pub fn redact_log_details(log: &str) -> String {
    log.lines()
        .map(redact_log_line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The words that come right before a quoted window title in the recorder's log lines
/// ("Active game detected: '…'", "Active app '…'", "Capture onto '…'", "capture for '…'",
/// "Game window '…'").
const TITLE_MARKERS: [&str; 5] = ["detected: '", "app '", "onto '", "for '", "window '"];

fn redact_log_line(line: &str) -> String {
    let mut line = line.to_string();
    // 1. Window titles: from the opening quote to the last quote on the line, because a
    //    title may itself contain apostrophes.
    let open = TITLE_MARKERS
        .iter()
        .filter_map(|m| line.find(m).map(|p| p + m.len()))
        .min();
    if let Some(open) = open {
        if let Some(len) = line[open..].rfind('\'') {
            line.replace_range(open..open + len, "[title]");
        }
    }
    // 2. "… -> <file>": the file name of a saved clip is the window title.
    if let Some(arrow) = line.rfind(" -> ") {
        let tail = line[arrow + 4..].trim_start();
        let b = tail.as_bytes();
        let is_path = tail.starts_with("%USERPROFILE%")
            || tail.starts_with(r"\\")
            || (b.len() > 2
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && (b[2] == b'\\' || b[2] == b'/'));
        if is_path {
            line.truncate(arrow + 4);
            line.push_str("[path]");
        }
    }
    // 3. Any other location outside the profile and the system folders.
    redact_absolute_paths(&line)
}

/// The recorder's status as it goes into the export. A "game" name is a window title: the
/// active game's, and that of every save under way (a save keeps the title it was started
/// under, which may be one the active game no longer shows). The executable is kept for
/// troubleshooting. Where the game is installed is nobody else's business either.
fn redact_telemetry(mut tel: serde_json::Value) -> serde_json::Value {
    fn redact_title(title: &mut serde_json::Value) {
        if title.as_str().is_some_and(|t| !t.is_empty() && t != "Desktop") {
            *title = serde_json::Value::String("[title redacted]".into());
        }
    }
    if let Some(title) = tel.get_mut("active_game") {
        redact_title(title);
    }
    if let Some(saves) = tel.get_mut("saves_in_progress").and_then(|s| s.as_array_mut()) {
        for title in saves.iter_mut().filter_map(|save| save.get_mut("game_name")) {
            redact_title(title);
        }
    }
    if let Some(obj) = tel.as_object_mut() {
        obj.remove("active_game_path");
    }
    tel
}

/// Replaces drive and network paths with `X:\[path]` / `\\[path]`. Paths under the user
/// profile are already `%USERPROFILE%\…` at this point and are left readable, as are the
/// system folders (they say which FFmpeg or driver file was involved, not who the user is).
fn redact_absolute_paths(line: &str) -> String {
    const KEEP: [&str; 3] = ["program files", "windows", "programdata"];
    const PATH_END: [char; 12] = ['"', '\'', ':', ',', ';', '(', ')', '<', '>', '|', '\r', '\n'];
    let b = line.as_bytes();
    let is_sep = |c: u8| c == b'\\' || c == b'/';
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < b.len() {
        let boundary =
            i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'\\' || b[i - 1] == b'%');
        let has3 = i + 2 < b.len();
        let drive =
            boundary && has3 && b[i].is_ascii_alphabetic() && b[i + 1] == b':' && is_sep(b[i + 2]);
        let unc = boundary
            && has3
            && b[i] == b'\\'
            && b[i + 1] == b'\\'
            && b[i + 2].is_ascii_alphanumeric();
        if !(drive || unc) {
            let Some(ch) = line[i..].chars().next() else {
                break;
            };
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let body_start = if drive { i + 3 } else { i + 2 };
        let end = line[body_start..]
            .find(PATH_END)
            .map_or(line.len(), |p| body_start + p);
        let body = &line[body_start..end];
        let first = body.trim_start_matches(['\\', '/']).to_ascii_lowercase();
        if drive && KEEP.iter().any(|k| first.starts_with(k)) {
            out.push_str(&line[i..end]);
        } else {
            out.push_str(if drive { &line[i..i + 3] } else { r"\\" });
            out.push_str("[path]");
            if body.ends_with(' ') {
                out.push(' ');
            }
        }
        i = end;
    }
    out
}

/// Returns a redacted copy of `AppConfig` serialized as pretty JSON (zero webhook names/IDs
/// or local user profile paths).
pub fn redact_config_json(
    cfg: &AppConfig,
    userprofile: Option<&str>,
    username: Option<&str>,
) -> String {
    let mut sanitized = cfg.clone();
    for (idx, wh) in sanitized.upload.discord_webhooks.iter_mut().enumerate() {
        wh.id = format!("redacted-{}", idx + 1);
        wh.name = format!("Webhook #{}", idx + 1);
    }
    // What the user chose to hide or ignore is itself private: report only how many entries.
    redact_list(&mut sanitized.privacy.blocked_title_substrings);
    redact_list(&mut sanitized.privacy.blocked_executables);
    redact_list(&mut sanitized.video.ignored_game_executables);
    redact_list(&mut sanitized.video.forced_game_executables);
    if sanitized.audio.mic_device_id.is_some() {
        sanitized.audio.mic_device_id = Some("[REDACTED]".into());
    }
    sanitized.buffer.clips_dir = redact_custom_path(&sanitized.buffer.clips_dir, userprofile);
    sanitized.buffer.ring_dir = sanitized
        .buffer
        .ring_dir
        .as_deref()
        .map(|p| redact_custom_path(p, userprofile));
    sanitized.ffmpeg_path = sanitized
        .ffmpeg_path
        .as_deref()
        .map(|p| redact_custom_path(p, userprofile));
    let raw = serde_json::to_string_pretty(&sanitized)
        .unwrap_or_else(|e| format!("{{\"serialize_error\": \"{e}\"}}"));
    redact_user_paths(&raw, userprofile, username)
}

/// Writes a standard DEFLATE-compressed PKZIP archive containing `(filename, content_bytes)` entries.
pub fn write_zip_archive(dest_path: &Path, entries: &[(&str, &[u8])]) -> Result<()> {
    let mut zip_bytes = Vec::new();
    let mut cd = Vec::new();

    for (name, plain) in entries {
        let lfh_offset = zip_bytes.len() as u32;
        let crc = crc32fast::hash(plain);
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(plain)?;
        let comp = enc.finish()?;
        let (method, payload): (u16, &[u8]) = if comp.len() < plain.len() {
            (8, &comp)
        } else {
            (0, plain)
        };

        zip_bytes.extend_from_slice(b"PK\x03\x04");
        zip_bytes.extend_from_slice(&20u16.to_le_bytes());
        zip_bytes.extend_from_slice(&0u16.to_le_bytes());
        zip_bytes.extend_from_slice(&method.to_le_bytes());
        zip_bytes.extend_from_slice(&0u16.to_le_bytes());
        zip_bytes.extend_from_slice(&0u16.to_le_bytes());
        zip_bytes.extend_from_slice(&crc.to_le_bytes());
        zip_bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        zip_bytes.extend_from_slice(&(plain.len() as u32).to_le_bytes());
        zip_bytes.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip_bytes.extend_from_slice(&0u16.to_le_bytes());
        zip_bytes.extend_from_slice(name.as_bytes());
        zip_bytes.extend_from_slice(payload);

        cd.extend_from_slice(b"PK\x01\x02");
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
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

    let cd_offset = zip_bytes.len() as u32;
    let cd_size = cd.len() as u32;
    zip_bytes.extend_from_slice(&cd);
    zip_bytes.extend_from_slice(b"PK\x05\x06");
    zip_bytes.extend_from_slice(&0u16.to_le_bytes());
    zip_bytes.extend_from_slice(&0u16.to_le_bytes());
    zip_bytes.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    zip_bytes.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    zip_bytes.extend_from_slice(&cd_size.to_le_bytes());
    zip_bytes.extend_from_slice(&cd_offset.to_le_bytes());
    zip_bytes.extend_from_slice(&0u16.to_le_bytes());

    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(dest_path, zip_bytes)
        .with_context(|| format!("Failed to write diagnostics zip {}", dest_path.display()))
}

pub fn create_sanitized_diagnostics_zip(
    paths: &LumaClipPaths,
    cfg: &AppConfig,
    telemetry: &DaemonTelemetry,
) -> Result<PathBuf> {
    let userprofile = std::env::var("USERPROFILE").ok();
    let username = std::env::var("USERNAME").ok();
    let scrub = |s: &str| redact_user_paths(s, userprofile.as_deref(), username.as_deref());

    let (hardware, hardware_error) = match probe_system_hardware() {
        Ok(hw) => (Some(hw), None),
        Err(e) => (None, Some(scrub(&format!("{e:#}")))),
    };
    let (ff_found, ff_path, ff_ver) = probe_ffmpeg_status(cfg.ffmpeg_path.as_deref());
    let sys_diag = SystemDiagnostics {
        app_version: env!("CARGO_PKG_VERSION"),
        generated_at_utc: Utc::now().to_rfc3339(),
        windows: query_windows_os_info(),
        hardware,
        hardware_error,
        ffmpeg: FfmpegDiagInfo {
            found: ff_found,
            path: ff_path.map(|p| scrub(&p.to_string_lossy())),
            version: ff_ver,
        },
    };

    let sys_json = scrub(&serde_json::to_string_pretty(&sys_diag)?);
    let tel_value = redact_telemetry(serde_json::to_value(telemetry)?);
    let tel_json = scrub(&serde_json::to_string_pretty(&tel_value)?);
    let cfg_json = redact_config_json(cfg, userprofile.as_deref(), username.as_deref());

    let log_tail = |name: &str, max_lines: usize| -> Option<String> {
        let content = std::fs::read_to_string(paths.data_dir.join(name)).ok()?;
        let lines: Vec<&str> = content.lines().collect();
        let start = lines.len().saturating_sub(max_lines);
        Some(redact_log_details(&scrub(&lines[start..].join("\n"))))
    };
    let recent_log = log_tail(log_file::LOG, 500)
        .unwrap_or_else(|| "No lumaclip.log file recorded yet.".to_string());
    // The rotated log holds the end of the previous session(s), e.g. a crash record.
    let previous_log = log_tail(log_file::PREVIOUS_LOG, 300).unwrap_or_default();

    let zip_name = format!(
        "lumaclip-diagnostics-{}.zip",
        Utc::now().format("%Y%m%d-%H%M%S")
    );
    let zip_path = paths.data_dir.join(zip_name);
    write_zip_archive(
        &zip_path,
        &[
            ("system_info.json", sys_json.as_bytes()),
            ("config_redacted.json", cfg_json.as_bytes()),
            ("telemetry.json", tel_json.as_bytes()),
            ("lumaclip_recent.log", recent_log.as_bytes()),
            ("lumaclip_previous.log", previous_log.as_bytes()),
        ],
    )?;

    Ok(zip_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumaclip_core::DiscordWebhookTarget;

    #[test]
    fn redacts_user_paths_and_secrets_in_config_and_logs() {
        let mut cfg = AppConfig::default_with_clips_dir(PathBuf::from(r"C:\Users\Alice\Videos\LumaClip"));
        cfg.ffmpeg_path = Some(PathBuf::from(r"C:\Users\Alice\Tools\ffmpeg.exe"));
        cfg.audio.mic_device_id = Some("secret-mic-device-id".into());
        cfg.upload.discord_webhooks.push(DiscordWebhookTarget {
            id: "secret-wh-id".into(),
            name: "Private Raid Channel".into(),
            has_secret: true,
        });

        let cfg_out = redact_config_json(&cfg, Some(r"C:\Users\Alice"), Some("Alice"));
        assert!(!cfg_out.contains("Alice"));
        assert!(!cfg_out.contains("secret-mic-device-id"));
        assert!(!cfg_out.contains("secret-wh-id"));
        assert!(!cfg_out.contains("Private Raid Channel"));
        assert!(cfg_out.contains("[REDACTED]"));
        assert!(cfg_out.contains("%USERPROFILE%"));

        let log_out = redact_user_paths(
            r"Saved C:\Users\Bob\AppData\Local\LumaClip\clip.mp4",
            Some(r"C:\Users\Alice"),
            Some("Alice"),
        );
        assert!(!log_out.contains("Bob"));
        assert!(log_out.contains("%USERPROFILE%"));

        // A Public/Default path earlier in the text must not stop the scan, and a profile
        // name with a space is removed whole.
        let multi = redact_user_paths(
            r"font C:\Users\Public\x.ttf then C:\Users\Mary Jane\clip.mp4 and D:\Users\Carl\a",
            None,
            None,
        );
        assert!(multi.contains(r"C:\Users\Public"));
        assert!(!multi.contains("Mary") && !multi.contains("Jane") && !multi.contains("Carl"));
    }

    #[test]
    fn diagnostics_do_not_ship_titles_lists_or_custom_folder_names() {
        let mut cfg = AppConfig::default_with_clips_dir(PathBuf::from(r"D:\Family Videos\Smith"));
        cfg.privacy.blocked_title_substrings = vec!["my bank".into(), "private".into()];
        cfg.privacy.blocked_executables = vec!["secretapp.exe".into()];
        cfg.video.ignored_game_executables = vec!["workthing.exe".into()];
        cfg.buffer.ring_dir = Some(PathBuf::from(r"\\nas-smith\share\buffer"));
        let out = redact_config_json(&cfg, Some(r"C:\Users\Alice"), Some("Alice"));
        for leaked in ["my bank", "secretapp", "workthing", "Smith", "nas-smith", "Family"] {
            assert!(!out.contains(leaked), "{leaked} leaked: {out}");
        }
        assert!(out.contains("[2 entries redacted]"));
        assert!(out.contains("<redacted>"));

        // Every recorder log line that carries a title or a saved-clip location.
        let raw = [
            "INFO Active game detected: 'Online Banking - It's Mine' (chrome.exe, PID 4)",
            "INFO Active app 'My Diary' (notepad.exe) ignored or blocked — returning to standby",
            "INFO Locked WGC Game-Window Capture onto 'Tax Return 2026' (PID 77) — survives alt-tab!",
            "INFO Locked WGC Game-Window Capture onto 'Tax Return 2026' (game.exe, PID 77) — survives alt-tab!",
            "WARN WGC attach failed (access denied), falling back to DXGI monitor capture for 'Tax Return 2026'",
            "INFO Game window 'Tax Return 2026' closed — returning to standby",
            r"INFO Saved replay 1b2c -> D:\Clips\Secret Game.mp4",
            r"INFO Saved replay 7d in 812 ms (35 ms of it until the newest frames were in the buffer) -> D:\Clips\Secret Game 4.mp4",
            "INFO Clip 7d: 306 MB, 120.0 s of footage; read 240 ms, written 310 ms, drive flush 190 ms, named 0 ms, library 4 ms",
            r"INFO Saved manual recording 9f -> %USERPROFILE%\Videos\LumaClip\Clips\Secret Game 2.mp4",
            r"INFO Recovered manual recording 9f (12 GOPs) -> \\nas-smith\share\Secret Game 3.mp4",
            r"INFO Started disk-spilled manual recording at E:\Smith Family\buffer\manual_1.spill",
            r"WARN could not open D:\Smith Family\x.bin: Access is denied. (os error 5)",
            r"INFO using C:\Program Files\LumaClip\ffmpeg.exe",
            "INFO Hot-reconfiguring pipeline: 1920x1080 (Hevc10Bit, 60) -> 2560x1440 (Hevc10Bit, 60)",
            "INFO ok",
        ]
        .join("\n");
        let log = redact_log_details(&raw);
        for leaked in [
            "Banking", "Diary", "Tax Return", "Secret Game", "Smith", "nas-smith", "manual_1",
        ] {
            assert!(!log.contains(leaked), "{leaked} leaked:\n{log}");
        }
        // What support needs is still there.
        for kept in [
            "(chrome.exe, PID 4)",
            "(notepad.exe) ignored or blocked",
            "WGC attach failed (access denied)",
            "Access is denied. (os error 5)",
            r"C:\Program Files\LumaClip\ffmpeg.exe",
            "1920x1080 (Hevc10Bit, 60) -> 2560x1440 (Hevc10Bit, 60)",
            // How long a save took, and where the time went.
            "Saved replay 7d in 812 ms (35 ms of it until the newest frames were in the buffer) -> [path]",
            "read 240 ms, written 310 ms, drive flush 190 ms, named 0 ms, library 4 ms",
            "INFO ok",
        ] {
            assert!(log.contains(kept), "{kept} was lost:\n{log}");
        }
        assert_eq!(log.lines().count(), raw.lines().count());
    }

    #[test]
    fn the_status_in_the_export_names_no_window_title() {
        let mut tel = DaemonTelemetry {
            active_game: Some("Online Banking - Mine".into()),
            active_game_exe: Some("chrome.exe".into()),
            active_game_path: Some(r"D:\Games\Secret Publisher\chrome.exe".into()),
            ..Default::default()
        };
        // A save keeps the title it was started under, also when the active one has changed.
        tel.saves_in_progress = vec![
            lumaclip_core::SaveInProgress {
                save_id: "save-1".into(),
                kind: lumaclip_core::SaveKind::Recording,
                game_name: "Tax Return 2026".into(),
            },
            lumaclip_core::SaveInProgress {
                save_id: "save-2".into(),
                kind: lumaclip_core::SaveKind::Replay,
                game_name: "Desktop".into(),
            },
        ];
        let out = redact_telemetry(serde_json::to_value(&tel).unwrap());
        let text = out.to_string();
        for leaked in ["Banking", "Tax Return", "Secret Publisher"] {
            assert!(!text.contains(leaked), "{leaked} leaked: {text}");
        }
        assert_eq!(out["active_game"], "[title redacted]");
        assert_eq!(out["active_game_exe"], "chrome.exe");
        assert!(out.get("active_game_path").is_none());
        // What a save is, and that one is under way, stays readable.
        assert_eq!(out["saves_in_progress"][0]["game_name"], "[title redacted]");
        assert_eq!(out["saves_in_progress"][0]["kind"], "recording");
        assert_eq!(out["saves_in_progress"][0]["save_id"], "save-1");
        assert_eq!(out["saves_in_progress"][1]["game_name"], "Desktop");
    }

    #[test]
    fn write_zip_archive_creates_valid_deflate_zip() {
        use flate2::read::DeflateDecoder;
        use std::io::Read;

        let tmp = std::env::temp_dir().join(format!("lumaclip_diag_zip_{}.zip", std::process::id()));
        let big = "hello diagnostics line\n".repeat(40);
        write_zip_archive(&tmp, &[("hello.txt", big.as_bytes())]).unwrap();

        let bytes = std::fs::read(&tmp).unwrap();
        assert!(bytes.starts_with(b"PK\x03\x04"));
        assert!(bytes.windows(4).any(|w| w == b"PK\x01\x02"));
        assert!(bytes.windows(4).any(|w| w == b"PK\x05\x06"));

        let name_len = u16::from_le_bytes([bytes[26], bytes[27]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[28], bytes[29]]) as usize;
        let comp_size = u32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]) as usize;
        let data_start = 30 + name_len + extra_len;
        let mut dec = DeflateDecoder::new(&bytes[data_start..data_start + comp_size]);
        let mut out = String::new();
        dec.read_to_string(&mut out).unwrap();
        assert_eq!(out, big);

        let _ = std::fs::remove_file(&tmp);
    }
}
