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

/// What a running game is called, found once and kept while it runs.
struct KnownName {
    /// From the store's files or from the window title: this stays.
    settled: Option<String>,
    /// From the program itself, used until there is something better.
    from_program: String,
}

/// The name a game is recorded under.
///
/// The store's own files come first: they give the same name every time. A window title
/// can carry a version, a mode or a server ("Minecraft 1.21 - Singleplayer"), and one game
/// then becomes several in the Library. For the same reason the first good answer stays the
/// name for as long as the program runs, whatever its title says later.
///
/// The first call for a program reads files; every later one is a look into a table.
pub fn resolve_game_name(
    pid: u32,
    exe_name: &str,
    full_path: Option<&str>,
    window_title: &str,
) -> String {
    static KNOWN: OnceLock<Mutex<HashMap<(u32, String), KnownName>>> = OnceLock::new();
    let key = (pid, full_path.unwrap_or("").to_string());
    let mut known = match KNOWN.get_or_init(|| Mutex::new(HashMap::new())).lock() {
        Ok(known) => known,
        Err(poisoned) => poisoned.into_inner(),
    };
    if known.len() >= 64 && !known.contains_key(&key) {
        known.clear();
    }
    let name = known.entry(key).or_insert_with(|| KnownName {
        settled: full_path.and_then(store_name_for_path),
        from_program: name_from_program(exe_name, full_path),
    });
    if name.settled.is_none() {
        name.settled = name_from_title(window_title, exe_name);
    }
    name.settled.as_ref().unwrap_or(&name.from_program).clone()
}

fn name_from_program(exe_name: &str, full_path: Option<&str>) -> String {
    ["ProductName", "FileDescription"]
        .into_iter()
        .filter_map(|field| read_pe_version_string(full_path?, field))
        .find(|name| is_plausible_metadata_title(name, exe_name))
        .unwrap_or_else(|| prettify_game_name(exe_name, full_path))
}

/// What to call a program that is not a game, in a sentence: "Notepad++", "Google Chrome".
pub(super) fn program_display_name(exe_name: &str, full_path: Option<&str>) -> String {
    let field = |name| full_path.and_then(|path| read_pe_version_string(path, name));
    pick_display_name(field("FileDescription"), field("ProductName"), exe_name)
}

/// The description names the program ("Microsoft Word", where the product is "Microsoft
/// Office"), but some makers write a whole sentence there.
fn pick_display_name(
    description: Option<String>,
    product: Option<String>,
    exe_name: &str,
) -> String {
    let is_a_name = |text: &String| text.chars().count() <= 40 && !text.contains([':', ';', ',']);
    description
        .filter(is_a_name)
        .or_else(|| product.filter(is_a_name))
        .unwrap_or_else(|| prettify_game_name(exe_name, None))
}

fn name_from_title(window_title: &str, exe_name: &str) -> Option<String> {
    let title = window_title.trim();
    if has_build_or_telemetry_junk(title) {
        return None;
    }
    let exe_stem = Path::new(exe_name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let steady = steady_part_of_title(title, &exe_stem);
    is_usable_window_title(steady, exe_name).then(|| steady.to_string())
}

/// The part of a title that is the same in every session: what stands before a version
/// number or a picture size ("Minecraft 1.21 - Singleplayer"), or the program's own name
/// when the title starts with it and goes on with something else ("osu! - Artist - Song").
fn steady_part_of_title<'a>(title: &'a str, exe_stem: &str) -> &'a str {
    if let Some(start) = title.get(..exe_stem.len()) {
        let rest = &title[start.len()..];
        let something_else_follows = rest.starts_with(':')
            || (rest.starts_with(' ')
                && rest.trim_start().starts_with(['-', '\u{2013}', '\u{2014}', '|', '(', '[']));
        if !start.is_empty() && start.eq_ignore_ascii_case(exe_stem) && something_else_follows {
            return start;
        }
    }
    let mut end = 0;
    for word in title.split(' ') {
        if end > 0 && is_version_or_size(word) {
            return title[..end].trim_end_matches(|c: char| {
                c.is_whitespace() || matches!(c, '-' | '\u{2013}' | '\u{2014}' | '|' | ':' | '(' | '[' | '*')
            });
        }
        end += word.len() + 1;
    }
    title
}

/// `1.21`, `v0.9.4b`, `(1920x1080)`, but not `2077` or `1.5+2.5`.
fn is_version_or_size(word: &str) -> bool {
    let word = word.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | '*'));
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if let Some((width, height)) = word.split_once(['x', 'X']) {
        return width.len() >= 3 && height.len() >= 3 && is_number(width) && is_number(height);
    }
    let version = word.strip_prefix(['v', 'V']).unwrap_or(word);
    let version = version.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    version.contains('.') && version.split('.').all(is_number)
}

/// Whether all clips of the program `exe_name` can be called `game_name`: the files of a
/// store say that its game is called so, and no other game is likely to have a program of
/// that name. Reads files, so it is not for the thread that captures.
pub fn is_name_for_every_clip(game_name: &str, exe_name: &str, full_path: &str) -> bool {
    !is_shared_by_many_games(exe_name)
        && !is_a_trial_version(game_name)
        && store_name_for_path(full_path).as_deref() == Some(game_name)
}

/// Whether many different games have a program of this name, because it says nothing or
/// belongs to what they are made with: an engine, an emulator, Java.
fn is_shared_by_many_games(exe_name: &str) -> bool {
    const SHARED: &[&str] = &[
        "app", "application", "boot", "demo", "engine", "gameclient", "loader", "main", "play",
        "player", "program", "project", "run", "runner", "start", "test", "unknown",
        // The names that engines give, and the ones of their examples.
        "hl", "mygame", "myproject", "shootergame", "unrealgame",
        // What a game runs in.
        "dosbox", "dotnet", "electron", "gzdoom", "java", "javaw", "love", "nw", "python",
        "pythonw", "rpg_rt",
    ];
    let stem = Path::new(exe_name).file_stem().unwrap_or_default().to_string_lossy();
    // `Client-Win64-Shipping`, `Game64`, `hl2`
    let base = strip_build_suffixes(stem.to_ascii_lowercase());
    let base = base.trim_end_matches(|c: char| c.is_ascii_digit());
    base.is_empty()
        || is_generic_exe_base(base)
        || SHARED.contains(&base)
        || super::is_emulator(exe_name)
}

/// "PUBG: Test Server", "Rust - Staging Branch": it has the program of the game itself,
/// whose clips are not to be named after it.
fn is_a_trial_version(game_name: &str) -> bool {
    const WORDS: &[&str] =
        &["alpha", "beta", "demo", "experimental", "playtest", "staging", "test", "testing"];
    let mut words = game_name.split(|c: char| !c.is_alphanumeric());
    words.any(|word| WORDS.iter().any(|w| w.eq_ignore_ascii_case(word)))
}

/// The game's name in the files its store keeps, for the stores that have such files.
fn store_name_for_path(full_path: &str) -> Option<String> {
    let epic_manifests = std::env::var("ProgramData")
        .map(|dir| Path::new(&dir).join(r"Epic\EpicGamesLauncher\Data\Manifests"))
        .ok();
    let name = steam_title_for_path(full_path)
        .or_else(|| {
            // The folder of the program and the ones above it, up to the game's own:
            // `Game\Project\Binaries\Win64\game.exe` is the deepest common layout.
            Path::new(full_path)
                .ancestors()
                .skip(1)
                .take(4)
                .filter(|folder| folder.parent().is_some()) // not the whole drive
                .find_map(|folder| {
                    gog_name(folder).or_else(|| xbox_name(folder)).or_else(|| ea_name(folder))
                })
        })
        .or_else(|| epic_name(full_path, &epic_manifests?))?;
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    (!name.is_empty() && name.chars().count() <= 100).then_some(name)
}

/// GOG puts `goggame-<number>.info` into the game's folder, and one more for every extra.
fn gog_name(folder: &Path) -> Option<String> {
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        let file = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !(file.starts_with("goggame-") && file.ends_with(".info")) {
            continue;
        }
        let Some(info) = read_json(&entry.path()) else {
            continue;
        };
        let is_an_extra = info
            .get("rootGameId")
            .is_some_and(|root| Some(root) != info.get("gameId"));
        if let (false, Some(name)) = (is_an_extra, info["name"].as_str()) {
            return Some(name.to_string());
        }
    }
    None
}

fn xbox_name(folder: &Path) -> Option<String> {
    let config = read_text(&folder.join("MicrosoftGame.config"))?;
    let name = xml_text(between(&config, "DefaultDisplayName=\"", "\"")?);
    // A translated name is only a reference to a text elsewhere.
    (!name.starts_with("ms-resource:")).then_some(name)
}

fn ea_name(folder: &Path) -> Option<String> {
    let data = read_text(&folder.join("__Installer").join("installerdata.xml"))?;
    let title = between(&data, "<gameTitle locale=\"en_US\">", "</gameTitle>")
        .or_else(|| between(&data, "<gameTitle", "</gameTitle>")?.split_once('>').map(|t| t.1))?;
    Some(xml_text(title))
}

/// The Epic launcher keeps one file per installed game, all in one folder.
fn epic_name(full_path: &str, manifests: &Path) -> Option<String> {
    for entry in std::fs::read_dir(manifests).ok()?.flatten() {
        if entry.path().extension().is_none_or(|ext| !ext.eq_ignore_ascii_case("item")) {
            continue;
        }
        let Some(item) = read_json(&entry.path()) else {
            continue;
        };
        let is_this_game = item["InstallLocation"]
            .as_str()
            .is_some_and(|folder| super::is_path_under_dir(full_path, folder));
        let is_an_extra = item["bIsApplication"].as_bool() == Some(false);
        if let (true, false, Some(name)) = (is_this_game, is_an_extra, item["DisplayName"].as_str())
        {
            return Some(name.to_string());
        }
    }
    None
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&read_text(path)?).ok()
}

/// A small text file in UTF-8 or, as some installers write it, UTF-16.
fn read_text(path: &Path) -> Option<String> {
    if std::fs::metadata(path).ok()?.len() > 4 * 1024 * 1024 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if let Some(utf16) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> =
            utf16.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        return Some(String::from_utf16_lossy(&units));
    }
    let utf8 = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    Some(String::from_utf8_lossy(utf8).into_owned())
}

fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let rest = &text[text.find(start)? + start.len()..];
    Some(&rest[..rest.find(end)?])
}

/// Text from an XML file with its `&amp;` and `&#8482;` written out.
fn xml_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw.trim();
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest[1..].split_once(';').and_then(|(code, after)| {
            let ch = match code {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                _ => {
                    let number = code.strip_prefix('#')?;
                    let value = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => number.parse().ok()?,
                    };
                    char::from_u32(value)?
                }
            };
            Some((ch, after))
        });
        match decoded {
            Some((ch, after)) => {
                out.push(ch);
                rest = after;
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::super::UNKNOWN_EXE_NAME;
    use super::*;
    use std::path::PathBuf;

    /// A folder of its own for one test, removed when the test ends.
    struct TestFolder(PathBuf);

    impl TestFolder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("lumaclip_{name}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }

        fn file(&self, path: &str, contents: impl AsRef<[u8]>) -> String {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, contents).unwrap();
            path.to_string_lossy().into_owned()
        }
    }

    impl Drop for TestFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_name_in_steams_files_beats_the_window_title() {
        let dir = TestFolder::new("steam_name");
        dir.file(
            r"steamapps\appmanifest_999999.acf",
            "\"AppState\"\n{\n\t\"appid\"\t\"999999\"\n\t\"name\"\t\"ARC Raiders Playtest\"\n\t\"installdir\"\t\"CodenameLarp\"\n}\n",
        );
        let game = dir.file(
            r"steamapps\common\CodenameLarp\Project\Binaries\Win64\PioneerGame-Win64-Shipping.exe",
            "",
        );
        for (pid, title) in [
            (4242, "Americas | larp 29 fps 34.8 ms/frame 6591 draws/frame"),
            (4243, "ARC Raiders 1.2.0 (connected to Frankfurt)"),
            (4244, ""),
        ] {
            assert_eq!(
                resolve_game_name(pid, "PioneerGame-Win64-Shipping.exe", Some(&game), title),
                "ARC Raiders Playtest",
                "{title}"
            );
        }
    }

    #[test]
    fn a_name_once_found_stays_while_the_program_runs() {
        let name = |pid, title| resolve_game_name(pid, "SomeGame-Win64-Shipping.exe", None, title);
        // No good title yet: the program's own name stands in ...
        assert_eq!(name(5151, "SomeGame 58 fps"), "Some Game");
        // ... until there is one, which then stays through every later title.
        assert_eq!(name(5151, "Some Great Game"), "Some Great Game");
        assert_eq!(name(5151, "Some Great Game - Level 2"), "Some Great Game");
        assert_eq!(name(5151, ""), "Some Great Game");
        // Another process starts afresh.
        assert_eq!(name(5152, "Another Title"), "Another Title");
    }

    #[test]
    fn a_title_gives_the_same_name_in_every_session() {
        for (exe, title, name) in [
            ("javaw.exe", "Minecraft 1.21 - Singleplayer", Some("Minecraft")),
            ("javaw.exe", "Minecraft* 1.20.1 - Multiplayer (3rd-party Server)", Some("Minecraft")),
            ("osu!.exe", "osu!", Some("osu!")),
            ("osu!.exe", "osu!  - xi - FREEDOM DiVE [FOUR DIMENSIONS]", Some("osu!")),
            ("Terraria.exe", "Terraria: Dig Peon, Dig!", Some("Terraria")),
            ("factorio.exe", "Factorio 1.1.110", Some("Factorio")),
            ("bg3.exe", "Baldur's Gate 3 (3440x1440) - (D3D11) - (8 + 8 WT)", Some("Baldur's Gate 3")),
            ("Bannerlord.exe", "Mount & Blade II: Bannerlord v1.2.9.34019", Some("Mount & Blade II: Bannerlord")),
            // Numbers and signs that belong to the name.
            ("Cyberpunk2077.exe", "Cyberpunk 2077", Some("Cyberpunk 2077")),
            ("eldenring.exe", "  ELDEN RING\u{2122}  ", Some("ELDEN RING\u{2122}")),
            ("kh.exe", "KINGDOM HEARTS HD 1.5+2.5 ReMIX", Some("KINGDOM HEARTS HD 1.5+2.5 ReMIX")),
            ("Stalker.exe", "S.T.A.L.K.E.R.: Shadow of Chernobyl", Some("S.T.A.L.K.E.R.: Shadow of Chernobyl")),
            ("DOOM.exe", "DOOM Eternal", Some("DOOM Eternal")),
            // Nothing to call a game by.
            ("game.exe", "Dolphin 5.0 | JIT64 | FPS: 60 - VPS: 60", None),
            ("game.exe", "game", None),
            ("game.exe", "1.0.3", None),
            ("game.exe", "", None),
        ] {
            assert_eq!(name_from_title(title, exe).as_deref(), name, "{title}");
        }
    }

    #[test]
    fn the_files_of_the_other_stores_are_understood() {
        let dir = TestFolder::new("store_names");

        // GOG: the file of an extra beside the game's own does not count.
        dir.file(
            r"GOG\Cyberpunk 2077\goggame-1000.info",
            r#"{"gameId":"1000","rootGameId":"2000","name":"Bonus Content"}"#,
        );
        dir.file(
            r"GOG\Cyberpunk 2077\goggame-2000.info",
            r#"{"gameId":"2000","rootGameId":"2000","name":"Cyberpunk 2077"}"#,
        );
        let gog = dir.file(r"GOG\Cyberpunk 2077\bin\x64\Cyberpunk2077.exe", "");
        assert_eq!(store_name_for_path(&gog).as_deref(), Some("Cyberpunk 2077"));

        // Xbox, written with a mark at the start of the file.
        dir.file(
            r"XboxGames\Pets\Content\MicrosoftGame.config",
            "\u{feff}<Game><ShellVisuals DefaultDisplayName=\"Cats &amp; Dogs&#x2122;\" Square44x44Logo=\"x\"/></Game>",
        );
        let xbox = dir.file(r"XboxGames\Pets\Content\Pets.exe", "");
        assert_eq!(store_name_for_path(&xbox).as_deref(), Some("Cats & Dogs\u{2122}"));
        // A name that only points to a translation elsewhere is no name.
        dir.file(
            r"XboxGames\Other\Content\MicrosoftGame.config",
            "<ShellVisuals DefaultDisplayName=\"ms-resource:AppName\"/>",
        );
        let other = dir.file(r"XboxGames\Other\Content\Other.exe", "");
        assert_eq!(store_name_for_path(&other), None);

        // EA, in UTF-16: English when there are several languages.
        let xml = "<gameTitles><gameTitle locale=\"de_DE\">Die Sims</gameTitle><gameTitle locale=\"en_US\">The Sims</gameTitle></gameTitles>";
        let mut utf16 = vec![0xFF, 0xFE];
        utf16.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
        dir.file(r"EA Games\Sims\__Installer\installerdata.xml", utf16);
        let ea = dir.file(r"EA Games\Sims\Game\Bin\TS.exe", "");
        assert_eq!(store_name_for_path(&ea).as_deref(), Some("The Sims"));

        // Epic: one folder with a file per installed game.
        let epic = dir.file(r"Anywhere\Alan\AlanWake2.exe", "");
        let install = dir.0.join(r"Anywhere\Alan").to_string_lossy().replace('\\', "/");
        dir.file(r"Manifests\broken.item", "{");
        dir.file(
            r"Manifests\a.item",
            format!(r#"{{"DisplayName":"Alan Wake 2 Extras","InstallLocation":"{install}","bIsApplication":false}}"#),
        );
        dir.file(
            r"Manifests\b.item",
            format!(r#"{{"DisplayName":"Alan Wake 2","InstallLocation":"{install}","bIsApplication":true}}"#),
        );
        let manifests = dir.0.join("Manifests");
        assert_eq!(epic_name(&epic, &manifests).as_deref(), Some("Alan Wake 2"));
        assert_eq!(epic_name(&gog, &manifests), None, "another folder");
    }

    #[test]
    fn older_clips_take_a_name_over_only_from_a_store_and_a_program_of_the_games_own() {
        let dir = TestFolder::new("every_clip");
        let install = |id: u32, name: &str, folder: &str, exe: &str| {
            dir.file(
                &format!(r"steamapps\appmanifest_{id}.acf"),
                format!("\"AppState\"\n{{\n\t\"name\"\t\"{name}\"\n\t\"installdir\"\t\"{folder}\"\n}}\n"),
            );
            dir.file(&format!(r"steamapps\common\{folder}\{exe}"), "")
        };
        let ring = install(1, "ELDEN RING", "ELDEN RING", "eldenring.exe");
        assert!(is_name_for_every_clip("ELDEN RING", "eldenring.exe", &ring));
        // The recorder calls the game by the title of its window.
        assert!(!is_name_for_every_clip("ELDEN RING\u{2122}", "eldenring.exe", &ring));
        let other = install(2, "To the Moon", "To the Moon", "Game.exe");
        assert!(!is_name_for_every_clip("To the Moon", "Game.exe", &other));
        let staging = install(3, "Rust - Staging Branch", "RustStaging", "RustClient.exe");
        assert!(!is_name_for_every_clip("Rust - Staging Branch", "RustClient.exe", &staging));

        for shared in [
            "game.exe", "Launcher.exe", "javaw.exe", "Client-Win64-Shipping.exe", "Game64.exe",
            "UnrealGame-Win64-Shipping.exe", "hl2.exe", "MyProject3.exe", "DOSBox.exe",
            "Dolphin.exe", UNKNOWN_EXE_NAME, "",
        ] {
            assert!(is_shared_by_many_games(shared), "{shared}");
        }
        for own in ["cs2.exe", "b1-Win64-Shipping.exe", "Hades2.exe", "RustClient.exe", "Gamedec.exe"] {
            assert!(!is_shared_by_many_games(own), "{own}");
        }
    }

    #[test]
    fn a_name_without_store_or_title_is_made_from_the_program_file() {
        assert_eq!(
            prettify_game_name(
                "Client-Win64-Shipping.exe",
                Some(r"D:\Games\WutheringWaves\Binaries\Win64\Client-Win64-Shipping.exe")
            ),
            "Wuthering Waves"
        );
        assert_eq!(prettify_game_name("Cyberpunk2077.exe", None), "Cyberpunk 2077");
    }

    #[test]
    fn a_program_is_called_what_its_maker_calls_it() {
        let name = |description: &str, product: &str, exe: &str| {
            let given = |text: &str| (!text.is_empty()).then(|| text.to_string());
            pick_display_name(given(description), given(product), exe)
        };
        assert_eq!(name("Microsoft Word", "Microsoft Office", "winword.exe"), "Microsoft Word");
        assert_eq!(
            name("Notepad++ : a free (GPL v3) source code editor", "Notepad++", "notepad++.exe"),
            "Notepad++"
        );
        assert_eq!(name("", "", "SomeTool.exe"), "Some Tool");
    }
}
