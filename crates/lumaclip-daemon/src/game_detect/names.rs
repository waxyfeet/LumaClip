use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};

fn is_generic_exe_base(base_lower: &str) -> bool {
    matches!(
        base_lower,
        "ue4game"
            | "ue5game"
            | "game"
            | "client"
            | "server"
            | "launcher"
            | "shipping"
            | "gamelaunchhelper"
    )
}

fn has_build_or_telemetry_junk(candidate: &str) -> bool {
    let lower = candidate.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        " fps",
        "fps ",
        "fps)",
        "fps]",
        "ms/frame",
        "ms_frame",
        "draws/frame",
        "draws_frame",
        "frametime",
        "frame time",
        "draw calls",
        "win64",
        "win32",
        "wingdk",
        "shipping",
        "development",
        "debuggame",
        "ue4game",
        "ue5game",
        "bootstrap",
    ];
    PATTERNS.iter().any(|pat| lower.contains(pat))
}

fn is_usable_window_title(window_title: &str, exe_name: &str) -> bool {
    let trimmed = window_title.trim();
    if trimmed.len() < 2 || trimmed.len() > 64 {
        return false;
    }
    if !trimmed.bytes().any(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    if has_build_or_telemetry_junk(trimmed) {
        return false;
    }
    let exe_stem = Path::new(exe_name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !exe_stem.is_empty()
        && trimmed.eq_ignore_ascii_case(&exe_stem)
        && (is_generic_exe_base(&exe_stem.to_ascii_lowercase())
            || has_build_or_telemetry_junk(&exe_stem))
    {
        return false;
    }
    true
}

fn is_plausible_metadata_title(candidate: &str, exe_name: &str) -> bool {
    let trimmed = candidate.trim();
    if trimmed.len() < 2 || trimmed.len() > 64 {
        return false;
    }
    if !trimmed.bytes().any(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    if has_build_or_telemetry_junk(trimmed) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "unreal engine" | "unrealengine" | "unity" | "unity player" | "game"
    ) {
        return false;
    }
    let exe_stem = Path::new(exe_name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !exe_stem.is_empty() && trimmed.eq_ignore_ascii_case(&exe_stem) {
        return false;
    }
    true
}

fn strip_build_suffixes(mut name: String) -> String {
    const SUFFIXES: &[&str] = &[
        "win64",
        "win32",
        "wingdk",
        "x64",
        "x86",
        "shipping",
        "development",
        "debuggame",
        "debug",
        "test",
    ];
    loop {
        let lower = name.to_ascii_lowercase();
        let mut stripped = false;
        for suf in SUFFIXES {
            if lower.ends_with(suf) && lower.len() > suf.len() {
                let prefix_end = lower.len() - suf.len();
                let sep = name.as_bytes()[prefix_end - 1];
                if matches!(sep, b'-' | b'_' | b'.' | b' ') {
                    name.truncate(prefix_end - 1);
                    stripped = true;
                    break;
                }
            }
        }
        if !stripped || name.is_empty() {
            break;
        }
    }
    name
}

fn split_camel_and_digits(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 {
            let prev = chars[i - 1];
            let next = chars.get(i + 1).copied();
            let boundary = (prev.is_ascii_lowercase() && c.is_ascii_uppercase())
                || (prev.is_ascii_digit() && c.is_ascii_uppercase())
                || (prev.is_ascii_uppercase()
                    && c.is_ascii_uppercase()
                    && next.is_some_and(|n| n.is_ascii_lowercase()))
                || (prev.is_ascii_alphabetic() && c.is_ascii_digit());
            if boundary && !out.ends_with(' ') {
                out.push(' ');
            }
        }
        out.push(c);
    }
    out
}

pub fn prettify_game_name(exe_name: &str, full_path: Option<&str>) -> String {
    let mut base = Path::new(exe_name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if base.is_empty() {
        if let Some(p) = full_path {
            base = Path::new(p)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
    }
    if base.is_empty() {
        return "Desktop".into();
    }

    base = strip_build_suffixes(base);

    if let Some(path) = full_path {
        if is_generic_exe_base(&base.to_ascii_lowercase()) {
            let normalized = path.replace('\\', "/");
            let segs: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
            for i in (1..segs.len()).rev() {
                if segs[i].eq_ignore_ascii_case("binaries") {
                    base = segs[i - 1].to_string();
                    break;
                }
            }
            if is_generic_exe_base(&base.to_ascii_lowercase()) && segs.len() >= 2 {
                base = segs[segs.len() - 2].to_string();
            }
        }
    }

    let spaced: String = base
        .chars()
        .map(|c| if matches!(c, '-' | '_' | '.') { ' ' } else { c })
        .collect();
    let split = split_camel_and_digits(&spaced);
    let cleaned = split.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        "Desktop".into()
    } else {
        cleaned
    }
}

fn extract_acf_field(acf: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\"", key.to_ascii_lowercase());
    for line in acf.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !lower.starts_with(&needle) {
            continue;
        }
        let rest = trimmed[needle.len()..].trim_start();
        if let Some(after_open) = rest.strip_prefix('"') {
            if let Some(end_quote) = after_open.find('"') {
                return Some(after_open[..end_quote].trim().to_string());
            }
        }
    }
    None
}

pub fn steam_title_for_path(full_path: &str) -> Option<String> {
    let normalized = full_path.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    let marker = "/steamapps/common/";
    let idx = lower.find(marker)?;
    let steamapps_dir = Path::new(&normalized[..idx]).join("steamapps");
    let after_common = &normalized[idx + marker.len()..];
    let install_dir = after_common
        .split('/')
        .find(|s| !s.is_empty())?;

    let entries = std::fs::read_dir(&steamapps_dir).ok()?;
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let fname_str = fname.to_string_lossy();
        let fname_lower = fname_str.to_ascii_lowercase();
        if !(fname_lower.starts_with("appmanifest_") && fname_lower.ends_with(".acf")) {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Some(acf_install) = extract_acf_field(&contents, "installdir") else {
            continue;
        };
        if acf_install.eq_ignore_ascii_case(install_dir) {
            if let Some(name) = extract_acf_field(&contents, "name") {
                if !name.is_empty() {
                    return Some(name);
                }
            }
        }
    }
    None
}

fn read_pe_version_string(full_path: &str, field: &str) -> Option<String> {
    if full_path.is_empty() || !Path::new(full_path).is_file() {
        return None;
    }
    let path_w: Vec<u16> = full_path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut handle = 0u32;
        let size = GetFileVersionInfoSizeW(PCWSTR(path_w.as_ptr()), Some(&mut handle));
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(PCWSTR(path_w.as_ptr()), 0, size, buf.as_mut_ptr() as *mut _)
            .is_err()
        {
            return None;
        }

        #[repr(C)]
        #[derive(Copy, Clone)]
        struct LangCp {
            lang: u16,
            cp: u16,
        }

        let tr_key: Vec<u16> = "\\VarFileInfo\\Translation\0".encode_utf16().collect();
        let mut xlate_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut xlate_bytes = 0u32;
        if !VerQueryValueW(
            buf.as_ptr() as *const _,
            PCWSTR(tr_key.as_ptr()),
            &mut xlate_ptr,
            &mut xlate_bytes,
        )
        .as_bool()
            || xlate_ptr.is_null()
            || (xlate_bytes as usize) < std::mem::size_of::<LangCp>()
        {
            return None;
        }

        let count = (xlate_bytes as usize) / std::mem::size_of::<LangCp>();
        let entries = std::slice::from_raw_parts(xlate_ptr as *const LangCp, count);
        for entry in entries {
            let sub = format!("\\StringFileInfo\\{:04x}{:04x}\\{field}", entry.lang, entry.cp);
            let sub_w: Vec<u16> = sub.encode_utf16().chain(std::iter::once(0)).collect();
            let mut val_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            let mut val_len = 0u32;
            if VerQueryValueW(
                buf.as_ptr() as *const _,
                PCWSTR(sub_w.as_ptr()),
                &mut val_ptr,
                &mut val_len,
            )
            .as_bool()
                && !val_ptr.is_null()
                && val_len > 1
            {
                let slice =
                    std::slice::from_raw_parts(val_ptr as *const u16, (val_len - 1) as usize);
                let text = String::from_utf16_lossy(slice)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        None
    }
}

#[derive(Clone)]
struct CachedTitleMeta {
    steam_name: Option<String>,
    product_name: Option<String>,
    file_desc: Option<String>,
    from_exe: String,
}

fn cached_title_meta(pid: u32, exe_name: &str, full_path: Option<&str>) -> CachedTitleMeta {
    static CACHE: OnceLock<Mutex<HashMap<(u32, String), CachedTitleMeta>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let path_key = full_path.unwrap_or("").to_string();
    let key = (pid, path_key);

    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.get(&key) {
            return hit.clone();
        }
    }

    let meta = CachedTitleMeta {
        steam_name: full_path.and_then(steam_title_for_path),
        product_name: full_path.and_then(|p| read_pe_version_string(p, "ProductName")),
        file_desc: full_path.and_then(|p| read_pe_version_string(p, "FileDescription")),
        from_exe: prettify_game_name(exe_name, full_path),
    };

    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 64 {
            guard.clear();
        }
        guard.insert(key, meta.clone());
    }
    meta
}

pub fn resolve_game_name(
    pid: u32,
    exe_name: &str,
    full_path: Option<&str>,
    window_title: &str,
) -> String {
    if is_usable_window_title(window_title, exe_name) {
        return window_title.trim().to_string();
    }

    let meta = cached_title_meta(pid, exe_name, full_path);
    for cand in [meta.steam_name, meta.product_name, meta.file_desc]
        .into_iter()
        .flatten()
    {
        if is_plausible_metadata_title(&cand, exe_name) {
            return cand;
        }
    }
    meta.from_exe
}

pub fn clean_game_name(exe_name: &str, window_title: &str) -> String {
    if is_usable_window_title(window_title, exe_name) {
        return window_title.trim().to_string();
    }
    let trimmed = window_title.trim();
    if !trimmed.is_empty() && trimmed.len() <= 64 && !has_build_or_telemetry_junk(trimmed) {
        return trimmed.to_string();
    }
    Path::new(exe_name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Desktop".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_game_name_prefers_short_title_and_falls_back_to_exe_stem() {
        assert_eq!(
            clean_game_name("eldenring.exe", "  ELDEN RING™  "),
            "ELDEN RING™"
        );
        assert_eq!(clean_game_name("valorant.exe", ""), "valorant");
        let long_title = "A".repeat(80);
        assert_eq!(clean_game_name("Cyberpunk2077.exe", &long_title), "Cyberpunk2077");
        assert_eq!(clean_game_name("", ""), "Desktop");
    }

    #[test]
    fn resolve_game_name_rejects_telemetry_titles_and_uses_steam_or_prettified_exe() {
        let root = std::env::temp_dir().join(format!(
            "lumaclip_steam_lookup_{}",
            std::process::id()
        ));
        let steamapps = root.join("steamapps");
        let game_bin = steamapps
            .join("common")
            .join("CodenameLarp")
            .join("Project")
            .join("Binaries")
            .join("Win64");
        std::fs::create_dir_all(&game_bin).unwrap();
        std::fs::write(
            steamapps.join("appmanifest_999999.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"999999\"\n\t\"name\"\t\"ARC Raiders Playtest\"\n\t\"installdir\"\t\"CodenameLarp\"\n}\n",
        )
        .unwrap();

        let exe_path = game_bin.join("PioneerGame-Win64-Shipping.exe");
        let exe_str = exe_path.to_string_lossy().into_owned();

        // Dynamic FPS/frame-time title is rejected -> resolves clean Steam title
        assert_eq!(
            resolve_game_name(
                4242,
                "PioneerGame-Win64-Shipping.exe",
                Some(&exe_str),
                "Americas | larp 29 fps 34.8 ms/frame 6591 draws/frame",
            ),
            "ARC Raiders Playtest"
        );

        // Clean existing window titles remain untouched (never splits existing Libraries)
        assert_eq!(
            resolve_game_name(4242, "PathOfExileSteam.exe", Some(&exe_str), "Path of Exile 2"),
            "Path of Exile 2"
        );
        assert_eq!(
            resolve_game_name(4242, "eldenring.exe", Some(&exe_str), "ELDEN RING™"),
            "ELDEN RING™"
        );

        // Prettified exe / Unreal folder fallback when no Steam manifest exists
        assert_eq!(
            prettify_game_name(
                "Client-Win64-Shipping.exe",
                Some(r"D:\Games\WutheringWaves\Binaries\Win64\Client-Win64-Shipping.exe")
            ),
            "Wuthering Waves"
        );
        assert_eq!(
            prettify_game_name("Cyberpunk2077.exe", None),
            "Cyberpunk 2077"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
