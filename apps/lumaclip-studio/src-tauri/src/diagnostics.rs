use crate::log_file::{LOG, PREVIOUS_LOG};
use crate::redact::{starts_record, Redactor};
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
    app_commit: Option<&'static str>,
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

/// Texts that are the same for many people. Every other one is replaced ([`Redactor`]).
const SYSTEM_TEXTS: &[&str] = &[
    "app_version",
    "app_commit",
    "generated_at_utc",
    "windows.",
    "hardware.gpu_name",
    "hardware.monitors.name",
    "hardware.monitors.device_name",
    "hardware_error",
    "ffmpeg.version",
];
const CONFIG_TEXTS: &[&str] = &[
    "video.capture_mode",
    "video.resolution",
    "video.codec",
    "video.quality_tier",
    "video.encoder_mode",
    "buffer.storage_mode",
    "hotkeys.",
    "export_choices.",
];
const CONFIG_PATHS: &[&str] = &["ffmpeg_path", "buffer.clips_dir", "buffer.ring_dir"];
const STATUS_TEXTS: &[&str] = &[
    "state",
    "capture_mode",
    "codec",
    "active_game_exe",
    "active_audio_tracks",
    "hotkey_warnings",
    "saves_in_progress.save_id",
    "saves_in_progress.kind",
    // Not the sentences of the health: they name the game and devices, and the codes say
    // the same.
    "health.lamp",
    "health.problems.code",
    "health.problems.fix",
];

/// Everything the archive holds, by file name.
fn entries(
    redactor: &Redactor,
    system: &SystemDiagnostics,
    cfg: &AppConfig,
    telemetry: &DaemonTelemetry,
    log_dir: &Path,
) -> Result<Vec<(&'static str, String)>> {
    let record = |mut value: serde_json::Value, known, paths| -> Result<String> {
        redactor.record(&mut value, known, paths);
        Ok(serde_json::to_string_pretty(&value)?)
    };
    let log_tail = |name: &str, max_lines: usize| -> Option<String> {
        let content = std::fs::read(log_dir.join(name)).ok()?;
        let content = String::from_utf8_lossy(&content);
        let lines: Vec<&str> = content.lines().collect();
        let mut tail = &lines[lines.len().saturating_sub(max_lines)..];
        // The end of a record says nothing without its beginning.
        while tail.first().is_some_and(|line| !starts_record(line)) {
            tail = &tail[1..];
        }
        Some(redactor.log(&tail.join("\n")))
    };
    Ok(vec![
        ("system_info.json", record(serde_json::to_value(system)?, SYSTEM_TEXTS, &["ffmpeg.path"])?),
        ("config_redacted.json", record(serde_json::to_value(cfg)?, CONFIG_TEXTS, CONFIG_PATHS)?),
        ("telemetry.json", record(serde_json::to_value(telemetry)?, STATUS_TEXTS, &[])?),
        ("lumaclip_recent.log", log_tail(LOG, 500).unwrap_or_else(|| "There is no log yet.".into())),
        // The end of what was written before, for example a record of a crash.
        ("lumaclip_previous.log", log_tail(PREVIOUS_LOG, 300).unwrap_or_default()),
    ])
}

pub fn create_sanitized_diagnostics_zip(
    paths: &LumaClipPaths,
    cfg: &AppConfig,
    telemetry: &DaemonTelemetry,
) -> Result<PathBuf> {
    let redactor = Redactor::new(cfg, std::env::var("USERPROFILE").ok());
    let (hardware, hardware_error) = match probe_system_hardware() {
        Ok(hw) => (Some(hw), None),
        Err(e) => (None, Some(redactor.log(&format!("{e:#}")))),
    };
    let (found, path, version) = probe_ffmpeg_status(cfg.ffmpeg_path.as_deref());
    let system = SystemDiagnostics {
        app_version: env!("CARGO_PKG_VERSION"),
        app_commit: crate::commands::shell::COMMIT,
        generated_at_utc: Utc::now().to_rfc3339(),
        windows: query_windows_os_info(),
        hardware,
        hardware_error,
        ffmpeg: FfmpegDiagInfo {
            found,
            path: path.map(|p| p.to_string_lossy().into_owned()),
            version,
        },
    };
    let entries = entries(&redactor, &system, cfg, telemetry, &paths.data_dir)?;
    let entries: Vec<(&str, &[u8])> =
        entries.iter().map(|(name, text)| (*name, text.as_bytes())).collect();

    let zip_name = format!(
        "lumaclip-diagnostics-{}.zip",
        Utc::now().format("%Y%m%d-%H%M%S")
    );
    let zip_path = paths.data_dir.join(zip_name);
    write_zip_archive(&zip_path, &entries)?;
    Ok(zip_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumaclip_core::DiscordWebhookTarget;

    /// Titles as they come: with quotes, commas, brackets and things that look like a log.
    const TITLES: [&str; 6] = [
        "Online Banking - It's Mine",
        "The Smiths' Diary (2026), part 2",
        "Tax Return 2026",
        r#"Say "Goodbye", Laura"#,
        "Hades II",
        r"C:\Windows\System32\cmd.exe - ping secret-host",
    ];
    /// Words from everything that must not be found in the archive.
    const PRIVATE: [&str; 34] = [
        "Banking", "s Mine", "s_Mine", "Smith", "Diary", "part 2", "Tax", "Goodbye", "Laura", "Hades",
        "secret-host", "Alice", "Bob", "Mary", "Jane", "Carl", "O'Brien", "Brien", "nas-", "Family",
        "secretapp", "workthing", "oddgame", "myvoice", "my bank", "Raid", "wh-id", "mic-device",
        "SERIAL", "api/webhooks", "Tools", "Mira", "AirPods", "Second line",
    ];

    /// What the recorder and the program write down, with a title in it.
    fn log_lines(title: &str) -> Vec<String> {
        let stem: String = title.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
        [
            format!("Active game detected: '{title}' (chrome.exe, PID 4)"),
            format!("Active app '{title}' (secretapp.exe) ignored or blocked — returning to standby"),
            format!("Locked WGC Game-Window Capture onto '{title}' (PID 77) — survives alt-tab!"),
            format!("WGC attach failed (access denied), falling back to DXGI monitor capture for '{title}'"),
            format!("Game window '{title}' closed — returning to standby"),
            format!("MAIN_THREAD_STALL elapsed_ms=2100 state=Buffering active_game=Some({title:?})"),
            format!(r"Saved replay 7d in 812 ms (35 ms of it) -> D:\Family Clips\{stem}_1.mp4"),
            format!(r"Saved manual recording 9f -> C:\Users\Alice\Videos\LumaClip\Clips\{stem}_2.mp4"),
            format!(r"Screenshot saved: D:\Family (old), Clips\{stem} (2).png (3840x2160, HDR)"),
            format!(r"Screenshot saved without its HDR original '\\nas-smith\share\{stem}.jxr': access denied"),
            format!(r"Failed to create temp MP4 at C:\Users\Alice\Videos\LumaClip\Clips\{stem}.mp4: Access is denied. (os error 5)"),
            format!(r"Skipping reconcile check for 'D:\It's mine\{stem}.mp4': not ready (os error 21)"),
            format!(r"Error opening input file D:\Clips\{stem}, two.mp4."),
            format!("Could not read {stem} 4.mp4 at all"),
        ]
        .into_iter()
        .collect()
    }

    fn everything_private() -> (AppConfig, DaemonTelemetry, SystemDiagnostics, String) {
        let mut cfg = AppConfig::default_with_clips_dir(PathBuf::from(r"D:\Family Videos\Smith"));
        cfg.ffmpeg_path = Some(PathBuf::from(r"D:\Tools\Carl\ffmpeg.exe"));
        cfg.buffer.ring_dir = Some(PathBuf::from(r"\\nas-smith\share\buffer"));
        cfg.audio.mic_device_id = Some("secret-mic-device-id".into());
        cfg.audio.voice_app_executables.push("myvoice.exe".into());
        cfg.video.monitor_id = Some(r"\\?\DISPLAY#DELA1C3#SERIAL&0&UID1#{e6f0}".into());
        cfg.video.ignored_game_executables = vec![r"D:\Tools\workthing.exe".into()];
        cfg.video.forced_game_executables = vec!["oddgame.exe".into()];
        cfg.privacy.blocked_title_substrings = vec!["my bank".into(), "private".into()];
        cfg.privacy.blocked_executables = vec!["SecretApp.exe".into()];
        cfg.upload.discord_webhooks.push(DiscordWebhookTarget {
            id: "secret-wh-id".into(),
            name: "Private Raid Channel".into(),
            has_secret: true,
        });
        let profile = r#"{"resolution":null,"fps":60,"replay_duration_secs":null,"capture_mode":null,"capture_cursor":null}"#;
        cfg.game_profiles.insert("oddgame.exe".into(), serde_json::from_str(profile).unwrap());

        let title = TITLES[0].to_string();
        let mut tel = DaemonTelemetry {
            active_game: Some(title.clone()),
            active_game_exe: Some("chrome.exe".into()),
            active_game_path: Some(r"D:\Games\Smith\chrome.exe".into()),
            hotkey_warnings: vec!["Save clip: Alt+F10 is taken by another program.".into()],
            ..Default::default()
        };
        tel.saves_in_progress = vec![lumaclip_core::SaveInProgress {
            save_id: "save-1".into(),
            kind: lumaclip_core::SaveKind::Recording,
            game_name: title.clone(),
        }];
        tel.health.game = Some(title.clone());
        tel.health.title = format!("Recording {title}");
        tel.health.line = "last 2:00 ready, without your voice".into();
        tel.health.problems = vec![lumaclip_core::HealthProblem {
            code: "no_microphone".into(),
            short: "without your voice".into(),
            text: "Headset (Mira's AirPods) cannot be opened.".into(),
            fix: None,
        }];

        let system = SystemDiagnostics {
            app_version: "1.2.1",
            app_commit: Some("49f2e01"),
            generated_at_utc: "2026-12-25T10:00:00+00:00".into(),
            windows: WindowsOsInfo {
                product_name: Some("Windows 11 Pro".into()),
                display_version: Some("25H2".into()),
                current_build: Some("26200".into()),
            },
            hardware: None,
            hardware_error: None,
            ffmpeg: FfmpegDiagInfo {
                found: true,
                path: Some(r"D:\Tools\Carl\ffmpeg.exe".into()),
                version: Some("ffmpeg version 9.1".into()),
            },
        };

        let mut log = Vec::new();
        for title in TITLES {
            log.extend(log_lines(title));
        }
        log.extend(
            [
                r"Data directory 'C:\Users\Mary Jane\AppData\Local' is not writable (denied); falling back to 'D:\Smith's Tools\x'",
                r"could not open D:\Smith Family\x.bin: Access is denied. (os error 5)",
                r"Clips folder D:\Videos (Smith, Family) is not available (The device is not ready. (os error 21))",
                r"Recovered manual recording 9f (12 GOPs) -> \\?\UNC\nas-smith\share\Hades_II_3.mp4",
                r"using \\?\D:\Tools\Bob\ffmpeg.exe",
                r"font C:\Users\Public\x.ttf then C:/Users/Bob/clip.mp4 and 'C:\Users\O'Brien\a'",
                "error sending request for url (https://discord.com/api/webhooks/1/abc)",
                r"using C:\Program Files\LumaClip\ffmpeg.exe",
                r"Active game detected: 'C:\Windows\Temp\my bank.txt' (notepad.exe, PID 6)",
                "Registered global hotkey 'Alt+F10' for Save clip (id=1)",
                r#"Alt+F1 is the key for "Take a screenshot""#,
                "No such filter: 'libplacebo'",
                "Hot-reconfiguring pipeline: 1920x1080 (Hevc10Bit, 60) -> 2560x1440 (Hevc10Bit, 60)",
                "Clip 7d: 306 MB, 120.0 s of footage; read 240 ms, written 310 ms, drive flush 190 ms",
                "The recording doesn't need the monitor's own rate",
                "Active game detected: 'Hades II\nSecond line' (game.exe, PID 5)",
                // As the sound lanes write them.
                r#"Track Microphone: listening to "Headset (Mira's AirPods)". "#,
                r#"Track Microphone: "Headset (Mira's AirPods)" broke off: The device is gone (0x88890004)"#,
                r#"Track Voice: listening to "Discord", "myvoice". "#,
                r#"Track Voice: the sound of "myvoice.exe" cannot be opened: Access is denied. (0x80070005)"#,
                r#"Track Other: listening to everything except "TeamSpeak". "#,
                "MyVoice is not running any more",
            ]
            .map(String::from),
        );
        let mut log: Vec<String> = log
            .into_iter()
            .map(|line| format!("2026-12-25T10:00:00.000000Z  INFO lumaclip_daemon::pipeline::recorder_loop: {line}"))
            .collect();
        log.push(String::new());
        log.push(
            r"[PANIC] 2026-12-25 10:00:01.000 thread='lumaclip-tray' at C:\Users\Bob\.cargo\registry\src\index\x-1.0\src\lib.rs:12:5: byte index 1 is not a char boundary; it is inside 'é' (bytes 0..2) of `Hades II`".into(),
        );
        log.push("Backtrace:\n   0: std::backtrace::Backtrace::create".into());
        (cfg, tel, system, log.join("\n"))
    }

    /// The README promises: no names of users, no Discord channels, no titles of windows.
    #[test]
    fn nothing_in_the_archive_names_a_person_a_window_or_a_folder() {
        let (cfg, tel, system, log) = everything_private();
        let dir = std::env::temp_dir().join(format!("lumaclip_diag_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(LOG), &log).unwrap();
        std::fs::write(dir.join(PREVIOUS_LOG), format!("Second line of a title' is left over\n{log}")).unwrap();
        let redactor = Redactor::new(&cfg, Some(r"C:\Users\Alice".into()));
        let entries = entries(&redactor, &system, &cfg, &tel, &dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        for (name, text) in &entries {
            for private in PRIVATE {
                let found = text.lines().find(|line| line.to_lowercase().contains(&private.to_lowercase()));
                assert_eq!(found, None, "{private} is in {name}");
            }
        }
        let entry = |name: &str| &entries.iter().find(|(n, _)| *n == name).unwrap().1;
        let has = |name: &str, texts: &[&str]| {
            for text in texts {
                assert!(entry(name).contains(text), "{text} is missing in {name}:\n{}", entry(name));
            }
        };
        // The same place is shown in the same way everywhere.
        has("system_info.json", &[r"D:\\[path]\\ffmpeg.exe", "Windows 11 Pro", "ffmpeg version 9.1", "49f2e01"]);
        has("config_redacted.json", &[r"D:\\[path]\\ffmpeg.exe", r#""save_replay": "Alt+F10""#, "av110_bit"]);
        has("config_redacted.json", &[r#""blocked_title_substrings": "[2 hidden]""#, r#""game_profiles": "[1 hidden]""#]);
        has("telemetry.json", &["no_microphone", "chrome.exe", "save-1", "Alt+F10 is taken by another program."]);
        for log in ["lumaclip_recent.log", "lumaclip_previous.log"] {
            has(
                log,
                &[
                    "Active game detected: '[hidden]' (chrome.exe, PID 4)",
                    "Active app '[hidden]' ([listed program]) ignored or blocked",
                    "WGC attach failed (access denied), falling back",
                    "state=Buffering active_game=Some(\"[hidden]\")",
                    r"Saved replay 7d in 812 ms (35 ms of it) -> D:\[path]",
                    r"Saved manual recording 9f -> %USERPROFILE%\Videos\LumaClip\Clips\[path]",
                    r"Screenshot saved: D:\[path] (3840x2160, HDR)",
                    r"at %USERPROFILE%\Videos\LumaClip\Clips\[path]: Access is denied. (os error 5)",
                    r"Skipping reconcile check for 'D:\[path]': not ready (os error 21)",
                    r"is not writable (denied); falling back to 'D:\[path]'",
                    r"could not open D:\[path]: Access is denied. (os error 5)",
                    r"Clips folder D:\[path] (os error 21)",
                    r"(12 GOPs) -> \\[path]",
                    r"using D:\[path]\ffmpeg.exe",
                    r"using C:\Program Files\LumaClip\ffmpeg.exe",
                    "error sending request for url ([hidden])",
                    "Registered global hotkey 'Alt+F10' for Save clip (id=1)",
                    r#"Alt+F1 is the key for "Take a screenshot""#,
                    "No such filter: 'libplacebo'",
                    "1920x1080 (Hevc10Bit, 60) -> 2560x1440 (Hevc10Bit, 60)",
                    "read 240 ms, written 310 ms, drive flush 190 ms",
                    "The recording doesn't need the monitor's own rate",
                    "(game.exe, PID 5)",
                    r#"Track Microphone: listening to "[hidden]"."#,
                    r#"Track Microphone: "[hidden]" broke off: The device is gone (0x88890004)"#,
                    r#"Track Voice: listening to "Discord", "[hidden]"."#,
                    r#"the sound of "[listed program]" cannot be opened: Access is denied. (0x80070005)"#,
                    r#"listening to everything except "TeamSpeak"."#,
                    "[listed program] is not running any more",
                    "thread='lumaclip-tray'",
                    r"\src\lib.rs:12:5: byte index 1 is not a char boundary",
                    "0: std::backtrace::Backtrace::create",
                ],
            );
        }
        assert_eq!(entry("lumaclip_recent.log").lines().count(), log.lines().count());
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

    /// Sentences call a program by its bare name. That can also be a word of the log.
    #[test]
    fn what_is_on_a_list_is_hidden_in_sentences_too_and_the_log_stays_readable() {
        let mut cfg = AppConfig::default_with_clips_dir(PathBuf::new());
        cfg.privacy.blocked_executables =
            vec!["Signal.exe".into(), r"D:\Tools\My Diary.exe".into(), "Zq.exe".into()];
        cfg.privacy.blocked_title_substrings = vec!["My Bank".into(), " ".into()];
        cfg.video.ignored_game_executables = vec!["game.exe".into(), "x.exe".into()];
        let redactor = Redactor::new(&cfg, None);
        for (line, shown) in [
            ("signal and My diary have closed", "[listed program] and [listed program] have closed"),
            ("The recording did not start: Zq is on screen", "The recording did not start: [listed program] is on screen"),
            ("Nothing to save: Hidden while my bank is on screen", "Nothing to save: Hidden while [hidden] is on screen"),
            ("Signals from (SIGNAL.EXE, PID 7)", "Signals from ([listed program], PID 7)"),
            ("The game runs in game.exe at 3840 x 2160", "The game runs in [listed program] at 3840 x 2160"),
        ] {
            assert_eq!(redactor.log(line), shown);
        }
    }
}
