//! What may leave this computer in a report about a problem. Names of windows, games and
//! people are replaced, and where things lie. Whatever is not known to be harmless counts
//! as a name: a title can be anything, also something that looks like part of the message.

use lumaclip_core::AppConfig;
use serde_json::Value;
use std::ops::Range;

const HIDDEN: &str = "[hidden]";
const HIDDEN_PATH: &str = "[path]";
const LISTED: &str = "[listed program]";
const PROFILE: &str = "%USERPROFILE%";

/// Names of folders and files that are the same on every computer.
const COMMON_NAMES: [&str; 25] = [
    "appdata", "local", "locallow", "roaming", "temp", "videos", "documents", "desktop", "downloads",
    "onedrive", "programs", "lumaclip", "com.lumaclip.studio", "config", "data", "cache", "clips",
    "exports", "screenshots", "config.toml", "clips.db", "lumaclip.log", "lumaclip.exe", "ffmpeg.exe",
    "ffprobe.exe",
];

/// Folders of Windows and of installed programs: they say which FFmpeg or which driver was
/// at work, not who the user is.
const SYSTEM_FOLDERS: [&str; 4] = ["program files", "program files (x86)", "windows", "programdata"];

/// How the names of recordings and pictures end. LumaClip names them after the game.
const NAMED_AFTER_GAMES: [&str; 13] = [
    "mp4", "mkv", "mov", "m4a", "png", "jxr", "jpg", "jpeg", "webp", "avif", "spill", "part", "tmp",
];
const OTHER_FILES: [&str; 14] = [
    "exe", "dll", "sys", "db", "luma", "toml", "json", "txt", "log", "ini", "zip", "lnk", "bin", "rs",
];

/// What messages put between quotes that is no name of the user's: technical words, what
/// the keys do, and the voice programs that are on everybody's list.
const HARMLESS: [&str; 27] = [
    "av1_10_bit", "hevc_10_bit", "av1_nvenc", "hevc_nvenc", "h264_nvenc", "libplacebo", "zscale",
    "tonemap", "aac", "yuv420p", "yuv420p10le", "p010le", "tv", "main", "<unnamed>",
    "tokio-runtime-worker", "Save clip", "Save the last 30 seconds", "Mark this moment",
    "Take a screenshot", "Take a picture", "Record until I stop", "Instant Replay on or off",
    "Discord", "Discord PTB", "Discord Canary", "TeamSpeak",
];

/// Words the log itself is written with. A program on a list can have one as its name
/// ("game.exe"): only "game.exe" is hidden then, or the log could not be read any more.
const OWN_WORDS: [&str; 62] = [
    "app", "audio", "buffer", "capture", "client", "clip", "clips", "codec", "config", "core",
    "daemon", "desktop", "device", "discord", "display", "driver", "editor", "encoder", "engine",
    "error", "events", "export", "ffmpeg", "ffprobe", "file", "frame", "game", "games", "image",
    "info", "library", "lumaclip", "main", "manager", "media", "monitor", "nvidia", "open",
    "pipeline", "play", "preview", "process", "program", "record", "recorder", "recording",
    "replay", "run", "screen", "server", "session", "settings", "sound", "start", "status",
    "stream", "track", "update", "video", "voice", "window", "windows",
];

pub(crate) struct Redactor {
    profile: Option<String>,
    /// What is on the user's own lists, and what stands there instead: the programs, among
    /// them those that must never be recorded, and the words that make a window private.
    listed: Vec<(String, &'static str)>,
}

impl Redactor {
    pub(crate) fn new(cfg: &AppConfig, profile: Option<String>) -> Self {
        let everybody_has = AppConfig::default_with_clips_dir(Default::default()).audio.voice_app_executables;
        let programs: Vec<String> = [
            &cfg.privacy.blocked_executables,
            &cfg.video.ignored_game_executables,
            &cfg.video.forced_game_executables,
            &cfg.audio.voice_app_executables,
        ]
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.rsplit(['\\', '/']).next())
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .map(|name| if name.ends_with(".exe") { name } else { name + ".exe" })
        .filter(|name| !everybody_has.iter().any(|known| known.eq_ignore_ascii_case(name)))
        .collect();
        // Sentences call a program "myvoice", and a private window by the words in its title.
        let bare = programs.iter().map(|name| (name.trim_end_matches(".exe"), LISTED));
        let words = cfg.privacy.blocked_title_substrings.iter().map(|words| (words.as_str(), HIDDEN));
        let mut listed: Vec<(String, &str)> = bare
            .chain(words)
            .map(|(name, instead)| (name.trim().to_ascii_lowercase(), instead))
            .filter(|(name, _)| name.chars().count() > 1 && !OWN_WORDS.contains(&name.as_str()))
            .chain(programs.iter().map(|name| (name.clone(), LISTED)))
            .collect();
        // "my game.exe" before "game.exe".
        listed.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
        let profile = profile
            .map(|folder| folder.trim().trim_end_matches(['\\', '/']).to_string())
            .filter(|folder| folder.len() > 3);
        Self { profile, listed }
    }

    /// Replaces the texts in a record, except those that are `known` ("video.codec", or
    /// "hotkeys." for all it holds), and shortens those that are `paths`. So a field that
    /// is new stays hidden until somebody has thought about it.
    pub(crate) fn record(&self, record: &mut Value, known: &[&str], paths: &[&str]) {
        self.field(record, "", known, paths);
    }

    fn field(&self, value: &mut Value, at: &str, known: &[&str], paths: &[&str]) {
        let is_known = known.iter().any(|k| *k == at || (k.ends_with('.') && at.starts_with(k)));
        let is_word = |name: &String| name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        match value {
            Value::String(text) if text.is_empty() => {}
            Value::String(text) if is_known => *text = self.without_listed(text),
            Value::String(text) if paths.contains(&at) => *text = self.path(text),
            Value::String(text) => *text = HIDDEN.into(),
            Value::Array(items) if !is_known && items.iter().any(Value::is_string) => {
                *value = format!("[{} hidden]", items.len()).into();
            }
            // Kept by name: the names are the user's, not the program's.
            Value::Object(fields) if !fields.keys().all(is_word) => {
                *value = format!("[{} hidden]", fields.len()).into();
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.field(item, at, known, paths)),
            Value::Object(fields) => {
                for (name, field) in fields {
                    let at = if at.is_empty() { name.clone() } else { format!("{at}.{name}") };
                    self.field(field, &at, known, paths);
                }
            }
            _ => {}
        }
    }

    /// The log without names and places. Every line stays, with what support needs of it:
    /// what happened, the file name of the program, error numbers, times and sizes.
    pub(crate) fn log(&self, text: &str) -> String {
        let mut clean = Vec::new();
        // A title can hold a line break. What is quoted then ends on a later line.
        let mut open = None;
        for line in text.lines() {
            let mut start = String::new();
            let mut rest = line;
            if let Some(quote) = open.take().filter(|_| !starts_record(line)) {
                start.push_str(HIDDEN);
                match line.rfind(quote) {
                    Some(end) => rest = &line[end + 1..],
                    None => {
                        open = Some(quote);
                        clean.push(start);
                        continue;
                    }
                }
            }
            let (shown, still_open) = self.line(rest);
            open = still_open;
            clean.push(start + &shown);
        }
        self.without_listed(&clean.join("\n"))
    }

    /// The line as it is shown, and the quote that does not end on it.
    fn line(&self, line: &str) -> (String, Option<char>) {
        let line = self.with_profile_named(&line.replace(r"\\?\UNC\", r"\\").replace(r"\\?\", ""));
        let mut shown = String::with_capacity(line.len());
        let mut open = None;
        let mut at = 0;
        while let Some(ch) = line[at..].chars().next() {
            let rest = &line[at..];
            let in_a_word = line[..at].ends_with(char::is_alphanumeric);
            at += match ch {
                '"' | '`' | '\'' if ch != '\'' || !in_a_word => {
                    let (text, len, is_open) = self.quoted(rest);
                    shown.push_str(&text);
                    open = is_open.then_some(ch);
                    len
                }
                _ if !in_a_word && starts_path(rest) => {
                    let len = path_len(rest);
                    shown.push_str(&self.path(&rest[..len]));
                    len
                }
                _ if !in_a_word && (rest.starts_with("https://") || rest.starts_with("http://")) => {
                    // The address of a Discord channel is the key to it.
                    let word = rest.split(char::is_whitespace).next().unwrap_or(rest);
                    let len = word.trim_end_matches(|c: char| c.is_ascii_punctuation() && c != '/').len();
                    shown.push_str(HIDDEN);
                    len
                }
                _ => {
                    shown.push(ch);
                    ch.len_utf8()
                }
            };
        }
        (without_bare_file_names(shown), open)
    }

    /// The quoted text at the start of `text` as it is shown, its length in `text`, and
    /// whether its end is missing.
    fn quoted(&self, text: &str) -> (String, usize, bool) {
        let (quote, inner) = text.split_at(1);
        if starts_path(inner) {
            // Up to the last quote before the next path: a folder can be called "It's mine".
            let mut own = inner;
            if let Some(next) = next_path(inner) {
                own = &inner[..next];
                own = own.strip_suffix(quote).unwrap_or(own);
            }
            return match own.rfind(quote) {
                Some(end) => (format!("{quote}{}{quote}", self.path(&own[..end])), end + 2, false),
                None => (format!("{quote}{HIDDEN_PATH}"), text.len(), true),
            };
        }
        if let Some(end) = inner.find(quote) {
            let closes = !inner[end + 1..].starts_with(char::is_alphanumeric);
            if closes && is_harmless(&inner[..end], quote) {
                return (text[..end + 2].to_string(), end + 2, false);
            }
        }
        // A title can hold quotes itself: everything up to the last one belongs to it.
        match inner.rfind(quote) {
            Some(end) => (format!("{quote}{HIDDEN}{quote}"), end + 2, false),
            None => (format!("{quote}{HIDDEN}"), text.len(), true),
        }
    }

    /// Of a path: the drive, or that it is in the user's own folder, and the names that are
    /// the same everywhere.
    pub(crate) fn path(&self, path: &str) -> String {
        let path = self.with_profile_named(path);
        let names: Vec<&str> = path.split(['\\', '/']).filter(|name| !name.is_empty()).collect();
        let is_common = |name: &str| COMMON_NAMES.contains(&name.to_ascii_lowercase().as_str());
        let Some((&start, names)) = names.split_first() else {
            return path;
        };
        let on_drive = start.len() == 2 && start.ends_with(':');
        let in_system = on_drive
            && names.first().is_some_and(|name| SYSTEM_FOLDERS.contains(&name.to_ascii_lowercase().as_str()));

        let kept = if (on_drive || start == PROFILE) && path.ends_with(".rs") {
            // A place in the program's own source text.
            names.len()
        } else if in_system {
            let last = names[names.len() - 1];
            let is_program = file_end(last, &["exe", "dll", "sys"]) == Some(last.len());
            let is_folder = names.len() == 1 || !last.contains([' ', '.']);
            names.len() - usize::from(!is_program && !is_folder)
        } else if start == PROFILE {
            names.iter().take_while(|name| is_common(name)).count()
        } else {
            0
        };
        let mut shown = if on_drive || start == PROFILE { start } else { "\\" }.to_string();
        for name in &names[..kept] {
            shown.push('\\');
            shown.push_str(name);
        }
        if kept < names.len() || shown == "\\" {
            shown.push('\\');
            shown.push_str(HIDDEN_PATH);
            // Which program or which of LumaClip's own files it was.
            if let Some(file) = names.last().filter(|name| name.contains('.') && is_common(name)) {
                shown.push('\\');
                shown.push_str(file);
            }
        }
        shown
    }

    /// Writes `%USERPROFILE%` for the user's own folder, and for that of anybody else.
    fn with_profile_named(&self, text: &str) -> String {
        let mut out = text.to_string();
        if let Some(own) = &self.profile {
            for written in [own.clone(), own.replace('\\', r"\\"), own.replace('\\', "/")] {
                out = replace_names(&out, &written, PROFILE);
            }
        }
        let mut from = 0;
        while let Some((folder, name)) = find_profile(&out, from) {
            let is_shared = ["", "public", "default"].contains(&out[name].to_ascii_lowercase().as_str());
            from = if is_shared {
                folder.end
            } else {
                out.replace_range(folder.clone(), PROFILE);
                folder.start + PROFILE.len()
            };
        }
        out
    }

    fn without_listed(&self, text: &str) -> String {
        self.listed
            .iter()
            .fold(text.to_string(), |text, (name, instead)| replace_names(&text, name, instead))
    }
}

/// Replaces a name wherever it stands by itself, whatever its capital letters.
fn replace_names(text: &str, name: &str, by: &str) -> String {
    let (lower, name) = (text.to_ascii_lowercase(), name.to_ascii_lowercase());
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (start, _) in lower.match_indices(&name) {
        let end = start + name.len();
        let in_a_word =
            text[..start].ends_with(char::is_alphanumeric) || text[end..].starts_with(char::is_alphanumeric);
        if !in_a_word {
            out.push_str(&text[done..start]);
            out.push_str(by);
            done = end;
        }
    }
    out.push_str(&text[done..]);
    out
}

/// The next folder of a user, `C:\Users\<name>`, and where the name in it is.
fn find_profile(text: &str, from: usize) -> Option<(Range<usize>, Range<usize>)> {
    let lower = text.to_ascii_lowercase();
    let (at, users) = [r":\users\", r":\\users\\", ":/users/"]
        .into_iter()
        .filter_map(|users| Some((from + lower[from..].find(users)?, users)))
        .min()?;
    let name = at + users.len();
    // A name can hold spaces, and "O'Brien" is one too.
    let ends = |(at, c): (usize, char)| match c {
        '\'' => !text[name + at + 1..].starts_with(char::is_alphanumeric),
        _ => "\\/\":<>|*?".contains(c),
    };
    let len = text[name..].char_indices().find(|at| ends(*at)).map(|(at, _)| at);
    let end = len.map_or(text.len(), |len| name + len);
    let drive = text[..at].chars().next_back().map_or(0, char::len_utf8);
    Some((at - drive..end, name..end))
}

/// Lines of the log begin with their date. Others belong to the one before.
pub(crate) fn starts_record(line: &str) -> bool {
    let b = line.as_bytes();
    let has_a_date = b.len() > 4 && b[..4].iter().all(u8::is_ascii_digit) && b[4] == b'-';
    has_a_date || line.starts_with("[PANIC]")
}

fn starts_path(text: &str) -> bool {
    let b = text.as_bytes();
    let on_drive = b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    let on_network = text.strip_prefix(r"\\").is_some_and(|name| name.starts_with(char::is_alphanumeric));
    on_drive || on_network || text.starts_with(PROFILE)
}

/// Where the next path begins, after the one that `text` starts with.
fn next_path(text: &str) -> Option<usize> {
    text.char_indices().map(|(at, _)| at).skip(3).find(|&at| {
        let in_a_name = text[..at].ends_with(|c: char| c.is_alphanumeric() || c == '\\');
        !in_a_name && starts_path(&text[at..])
    })
}

/// How much of the text belongs to the path it starts with. In doubt more: a report can do
/// without the end of a sentence, but must not hold half a name.
fn path_len(text: &str) -> usize {
    let mut own = &text[..next_path(text).unwrap_or(text.len())];
    own = &own[..own.find(" -> ").unwrap_or(own.len())];
    // No name can hold these. (The second letter is the colon after the drive.)
    let end = own.char_indices().skip(2).find(|(_, c)| ":\"<>|*?".contains(*c));
    own = &own[..end.map_or(own.len(), |(at, _)| at)];
    let last_name = own.find(['\\', '/']).and_then(|first| own.rfind(&own[first..first + 1])).unwrap_or(0);
    let all: Vec<&str> = NAMED_AFTER_GAMES.into_iter().chain(OTHER_FILES).collect();
    match file_end(own, &all).filter(|end| *end > last_name) {
        Some(end) => end,
        None => own.find(" (os error").unwrap_or(own.len()),
    }
}

/// Where the last file name with one of these ends stops. Names can hold spaces, commas
/// and brackets; how they end is the only thing that can be told.
fn file_end(text: &str, ends: &[&str]) -> Option<usize> {
    text.match_indices('.')
        .filter_map(|(dot, _)| {
            let end = text[dot + 1..].split(|c: char| !c.is_ascii_alphanumeric()).next()?;
            let has_a_name = !text[..dot].is_empty() && !text[..dot].ends_with(char::is_whitespace);
            let is_file = has_a_name && ends.iter().any(|known| known.eq_ignore_ascii_case(end));
            is_file.then_some(dot + 1 + end.len())
        })
        .last()
}

/// Hides the names of recordings and pictures that stand in a line without their folder.
/// Where such a name begins cannot be told: it is taken to reach back to the last sign
/// that no name can hold.
fn without_bare_file_names(line: String) -> String {
    let Some(end) = file_end(&line, &NAMED_AFTER_GAMES) else {
        return line;
    };
    let sign = line[..end].rfind(|c| ":\"<>|*?\\/".contains(c)).map_or(0, |at| at + 1);
    let start = end - line[sign..end].trim_start().len();
    without_bare_file_names(line[..start].to_string()) + "[file]" + &line[end..]
}

/// Whether a text between quotes is certainly no name of a window: the file name of a
/// program, a key, a thread, a word of LumaClip's own, or code.
fn is_harmless(text: &str, quote: &str) -> bool {
    if quote == "`" {
        // The messages about a crash quote code in this way, and also the text at fault.
        return text.contains("::") || text.contains("==") || ["Err", "Ok", "None", "Some"].contains(&text);
    }
    let lower = text.to_ascii_lowercase();
    let is_program = !text.contains(['\\', '/']) && (lower.ends_with(".exe") || lower.ends_with(".dll"));
    let is_function_key = lower.strip_prefix('f').is_some_and(|number| number.parse::<u8>().is_ok());
    let is_combination = !text.contains(' ')
        && lower.split_once('+').is_some_and(|(first, _)| ["ctrl", "alt", "shift", "win"].contains(&first));
    let is_thread = lower.starts_with("lumaclip-") && !text.contains(' ');
    is_program || is_function_key || is_combination || is_thread || HARMLESS.contains(&text)
}
