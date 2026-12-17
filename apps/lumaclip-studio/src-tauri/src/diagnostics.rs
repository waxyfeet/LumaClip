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

/// Removes window titles and saved-clip paths from log text. Titles can be anything the user
/// had open (including windows the Privacy Guard exists to hide).
pub fn redact_log_details(log: &str) -> String {
    log.lines()
        .map(|line| {
            let mut line = line.to_string();
            for marker in ["Active game detected: '", "Active app '"] {
                if let Some(start) = line.find(marker) {
                    let title_start = start + marker.len();
                    // The title ends at the quote that precedes " (<exe>".
                    if let Some(len) = line[title_start..].rfind("' (") {
                        line.replace_range(title_start..title_start + len, "[title]");
                    }
                }
            }
            if line.contains("Saved replay") {
                if let Some(arrow) = line.find(" -> ") {
                    line.truncate(arrow);
                    line.push_str(" -> [path]");
                }
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Returns a redacted copy of `AppConfig` serialized as pretty JSON (zero OAuth client IDs,
/// webhook names/IDs, or local user profile paths).
pub fn redact_config_json(
    cfg: &AppConfig,
    userprofile: Option<&str>,
    username: Option<&str>,
) -> String {
    let mut sanitized = cfg.clone();
    if sanitized.upload.youtube_client_id.is_some() {
        sanitized.upload.youtube_client_id = Some("[REDACTED]".into());
    }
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
    // The active "game" name is a window title; keep the executable for troubleshooting.
    let mut tel_value = serde_json::to_value(telemetry)?;
    if let Some(title) = tel_value.get_mut("active_game") {
        if title.as_str().is_some_and(|t| !t.is_empty() && t != "Desktop") {
            *title = serde_json::Value::String("[title redacted]".into());
        }
    }
    let tel_json = scrub(&serde_json::to_string_pretty(&tel_value)?);
    let cfg_json = redact_config_json(cfg, userprofile.as_deref(), username.as_deref());

    let log_tail = |name: &str, max_lines: usize| -> Option<String> {
        let content = std::fs::read_to_string(paths.data_dir.join(name)).ok()?;
        let lines: Vec<&str> = content.lines().collect();
        let start = lines.len().saturating_sub(max_lines);
        Some(scrub(&redact_log_details(&lines[start..].join("\n"))))
    };
    let recent_log = log_tail("lumaclip.log", 500)
        .unwrap_or_else(|| "No lumaclip.log file recorded yet.".to_string());
    // The rotated log holds the end of the previous session(s), e.g. a crash record.
    let previous_log = log_tail("lumaclip.prev.log", 300).unwrap_or_default();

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
        cfg.upload.youtube_client_id = Some("123456-secret.apps.googleusercontent.com".into());
        cfg.upload.discord_webhooks.push(DiscordWebhookTarget {
            id: "secret-wh-id".into(),
            name: "Private Raid Channel".into(),
            has_secret: true,
        });

        let cfg_out = redact_config_json(&cfg, Some(r"C:\Users\Alice"), Some("Alice"));
        assert!(!cfg_out.contains("Alice"));
        assert!(!cfg_out.contains("123456-secret"));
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

        let log = redact_log_details(
            "INFO Active game detected: 'Online Banking - It's Mine' (chrome.exe, PID 4)\nINFO Saved replay 1b2c -> D:\\Clips\\Secret Game.mp4\nINFO ok",
        );
        assert!(!log.contains("Banking") && !log.contains("Secret Game"), "{log}");
        assert!(log.contains("(chrome.exe, PID 4)") && log.contains("INFO ok"));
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
