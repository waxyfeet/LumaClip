//! The log on the disk: what goes into it, and a new file before it grows too large.

use parking_lot::Mutex;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

pub(crate) const LOG: &str = "lumaclip.log";
/// What was in the log before it was turned over the last time.
pub(crate) const PREVIOUS_LOG: &str = "lumaclip.prev.log";
/// `debug` in this file next to the log, or in the environment variable, makes the log
/// more detailed from the next start on.
const LEVEL_FILE: &str = "log-level.txt";
const LEVEL_VARIABLE: &str = "LUMACLIP_LOG";
const LIMIT: u64 = 2 * 1024 * 1024;

/// Sends what the program has to say to `lumaclip.log` in the data folder.
pub(crate) fn start(data_dir: &Path) {
    let _ = std::fs::create_dir_all(data_dir);
    let asked = std::env::var(LEVEL_VARIABLE)
        .map(String::into_bytes)
        .or_else(|_| std::fs::read(data_dir.join(LEVEL_FILE)))
        .unwrap_or_default();
    let lines = tracing_subscriber::registry().with(levels(&asked));
    let _ = match LogFile::open(data_dir, LIMIT) {
        Ok(file) => {
            let to_file = tracing_subscriber::fmt::layer().with_ansi(false).with_writer(file);
            lines.with(to_file).try_init()
        }
        Err(_) => lines.with(tracing_subscriber::fmt::layer()).try_init(),
    };
}

/// How much is written down. Only LumaClip's own parts become more talkative: what the
/// libraries say in detail is of no help here and can hold addresses that are secret.
fn levels(asked: &[u8]) -> Targets {
    // Letters only: Notepad and PowerShell put marks and zeros between and around them.
    let word: String = asked.iter().filter(|b| b.is_ascii_alphabetic()).map(|b| *b as char).collect();
    let ours = word.parse().unwrap_or(LevelFilter::INFO).max(LevelFilter::INFO);
    Targets::new()
        .with_default(LevelFilter::INFO)
        .with_target("lumaclip", ours)
        .with_target("LumaClip", ours)
}

/// The open log.
#[derive(Clone)]
struct LogFile(Arc<Open>);

struct Open {
    dir: PathBuf,
    limit: u64,
    file: Mutex<File>,
    len: AtomicU64,
    turning_over: AtomicBool,
}

impl LogFile {
    fn open(dir: &Path, limit: u64) -> io::Result<Self> {
        if std::fs::metadata(dir.join(LOG)).is_ok_and(|log| log.len() > limit) {
            set_aside(dir);
        }
        let (file, len) = open_log(dir)?;
        Ok(Self(Arc::new(Open {
            dir: dir.to_path_buf(),
            limit,
            file: Mutex::new(file),
            len: AtomicU64::new(len),
            turning_over: AtomicBool::new(false),
        })))
    }

    /// Nobody who has something to write waits for this, except while the files change
    /// places in memory. What is written until then ends up in the old one.
    fn turn_over(&self) {
        set_aside(&self.0.dir);
        let len = match open_log(&self.0.dir) {
            Ok((file, len)) => {
                let old = std::mem::replace(&mut *self.0.file.lock(), file);
                drop(old);
                len
            }
            // It goes on in the old file, and is tried again after as much again.
            Err(_) => 0,
        };
        self.0.len.store(len, Ordering::Relaxed);
        self.0.turning_over.store(false, Ordering::Release);
    }
}

impl Write for &LogFile {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        let written = self.0.file.lock().write(line)?;
        let len = self.0.len.fetch_add(written as u64, Ordering::Relaxed) + written as u64;
        if len > self.0.limit && !self.0.turning_over.swap(true, Ordering::AcqRel) {
            // On a thread of its own: this one may be taking the pictures of the game.
            let log = self.clone();
            let started = std::thread::Builder::new()
                .name("lumaclip-log".into())
                .spawn(move || log.turn_over());
            if started.is_err() {
                self.0.turning_over.store(false, Ordering::Release);
            }
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogFile {
    type Writer = &'a LogFile;

    fn make_writer(&'a self) -> Self::Writer {
        self
    }
}

fn open_log(dir: &Path) -> io::Result<(File, u64)> {
    let file = OpenOptions::new().create(true).append(true).open(dir.join(LOG))?;
    let len = file.metadata()?.len();
    Ok((file, len))
}

/// Makes the log the previous one. It is kept because it holds what a report about a
/// problem needs most: how the last session ended, down to the record of a crash.
fn set_aside(dir: &Path) {
    let (log, previous) = (dir.join(LOG), dir.join(PREVIOUS_LOG));
    if std::fs::rename(&log, &previous).is_err() {
        // Another program has it open just now. Its content can still be moved.
        let _ = std::fs::copy(&log, &previous);
        let _ = std::fs::write(&log, b"");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use tracing::Level;

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("lumaclip_log_{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn lines(&self, name: &str) -> Vec<String> {
            let text = std::fs::read_to_string(self.0.join(name)).unwrap_or_default();
            text.lines().map(str::to_string).collect()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_log_is_turned_over_while_it_is_written_and_loses_no_line() {
        let folder = Folder::new();
        let log = LogFile::open(&folder.0, 40_000).unwrap();
        // 60 KB in all: over the limit once.
        std::thread::scope(|scope| {
            for writer in 0..4 {
                let log = &log;
                scope.spawn(move || {
                    for line in 0..150 {
                        let text = format!("{:<99}\n", format!("line {line} of writer {writer}"));
                        (&mut &*log).write_all(text.as_bytes()).unwrap();
                    }
                });
            }
        });
        wait_until("the log was not turned over", || {
            folder.0.join(PREVIOUS_LOG).exists() && !log.0.turning_over.load(Ordering::Acquire)
        });
        (&mut &log).write_all(b"afterwards\n").unwrap();

        let (before, now) = (folder.lines(PREVIOUS_LOG), folder.lines(LOG));
        assert!(before.len() >= 400, "{}", before.len());
        assert_eq!(now.last().map(String::as_str), Some("afterwards"));
        let mut all: Vec<_> = before.into_iter().chain(now).collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 601);
    }

    #[test]
    fn a_log_that_was_too_large_already_is_turned_over_at_the_start() {
        let folder = Folder::new();
        std::fs::write(folder.0.join(LOG), "from last time\n".repeat(10)).unwrap();
        std::fs::write(folder.0.join(PREVIOUS_LOG), "older").unwrap();
        let _log = LogFile::open(&folder.0, 100).unwrap();
        assert_eq!(folder.lines(PREVIOUS_LOG).len(), 10);
        assert!(folder.lines(LOG).is_empty());

        // Below the limit it goes on where it was.
        std::fs::write(folder.0.join(LOG), "short\n").unwrap();
        let log = LogFile::open(&folder.0, 100).unwrap();
        (&mut &log).write_all(b"next\n").unwrap();
        assert_eq!(folder.lines(LOG), ["short", "next"]);
    }

    #[test]
    fn the_log_can_be_made_more_detailed_but_not_silenced() {
        let shows = |asked: &[u8], target: &str, level: Level| levels(asked).would_enable(target, &level);
        for usual in [&b""[..], b"nonsense", b"error", b"off"] {
            assert!(shows(usual, "lumaclip_daemon::pipeline", Level::INFO), "{usual:?}");
            assert!(!shows(usual, "lumaclip_daemon::pipeline", Level::DEBUG), "{usual:?}");
        }
        let utf16 = [&[0xff, 0xfe][..], &"debug\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>()[..]].concat();
        for detailed in [&b"debug"[..], b"DEBUG\r\n", b"\xef\xbb\xbfdebug", &utf16[..]] {
            assert!(shows(detailed, "lumaclip_capture::wgc_capture", Level::DEBUG), "{detailed:?}");
            assert!(shows(detailed, "LumaClip::tray", Level::DEBUG), "{detailed:?}");
            assert!(!shows(detailed, "hyper::client", Level::DEBUG), "{detailed:?}");
        }
    }
}
