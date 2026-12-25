//! Takes a manual recording to the disk on a thread of its own.

use crate::ring::{drive_name, why_not_written, GopChunk, GopSpillFile};
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::thread::JoinHandle;

/// How much footage may wait for the drive: ten seconds at 200 Mbit/s.
const MAX_WAITING_BYTES: u64 = 256 * 1024 * 1024;

const STOPPED_UNEXPECTEDLY: &str = "The recording stopped unexpectedly.";

/// Writes a manual recording without ever making the recorder wait. When the drive fails or
/// does not keep up, the recording ends there: nothing more is taken, [`Self::failed`] says
/// why, and everything up to that point can be saved.
///
/// Dropped without [`Self::finish`] it still writes what it was given.
pub struct SpillWriter {
    path: PathBuf,
    pieces: mpsc::Sender<Arc<GopChunk>>,
    state: Arc<SpillState>,
    max_waiting_bytes: u64,
    thread: JoinHandle<Result<GopSpillFile>>,
}

#[derive(Default)]
struct SpillState {
    waiting_bytes: AtomicU64,
    /// Set once, by whatever went wrong first.
    failure: OnceLock<String>,
}

/// What a recording leaves for the save.
pub struct FinishedSpill {
    /// The footage, and the clips it makes ([`GopSpillFile::parts`]).
    pub file: GopSpillFile,
    /// Why it ends before the recording was stopped, in words for the user.
    pub failure: Option<String>,
}

impl SpillWriter {
    /// Starts a recording at `path`. The file is made on the writer's own thread, because a
    /// drive that sleeps takes seconds to answer. When it cannot be made,
    /// [`Self::failed`] says so.
    pub fn create(path: &Path) -> Result<Self> {
        Self::start(path, MAX_WAITING_BYTES, GopSpillFile::push_gop)
    }

    fn start(
        path: &Path,
        max_waiting_bytes: u64,
        mut store: impl FnMut(&mut GopSpillFile, &GopChunk) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let (pieces, incoming) = mpsc::channel::<Arc<GopChunk>>();
        let state = Arc::new(SpillState::default());
        let (thread_path, thread_state) = (path.to_path_buf(), Arc::clone(&state));
        let thread = std::thread::Builder::new()
            .name("lumaclip-recording-io".into())
            .spawn(move || {
                let fail = |e: &anyhow::Error| {
                    tracing::error!("The recording ends here, its file cannot be written: {e:#}");
                    let _ = thread_state.failure.set(why_not_written(e, &thread_path));
                };
                let mut file = GopSpillFile::create(&thread_path).inspect_err(|e| fail(e))?;
                // Ends when the writer is finished or dropped, and all that waited is stored.
                for gop in incoming {
                    if let Err(e) = store(&mut file, &gop) {
                        fail(&e);
                        break;
                    }
                    thread_state.waiting_bytes.fetch_sub(footage_bytes(&gop), Ordering::Relaxed);
                }
                Ok(file)
            })
            .context("Failed to start the thread that writes the recording")?;
        Ok(Self {
            path: path.to_path_buf(),
            pieces,
            state,
            max_waiting_bytes,
            thread,
        })
    }

    /// Hands over the next piece. Never waits, whatever the drive does. `false`: the
    /// recording has ended, this piece is not part of it any more.
    pub fn push(&self, gop: Arc<GopChunk>) -> bool {
        if self.failed().is_some() {
            return false;
        }
        let bytes = footage_bytes(&gop);
        let waiting = self.state.waiting_bytes.load(Ordering::Relaxed);
        if waiting > 0 && waiting + bytes > self.max_waiting_bytes {
            let why = format!("{} is too slow for this recording.", drive_name(&self.path));
            tracing::error!("{why} {} MB are waiting to be written", waiting / (1024 * 1024));
            let _ = self.state.failure.set(why);
            return false;
        }
        self.state.waiting_bytes.fetch_add(bytes, Ordering::Relaxed);
        let taken = self.pieces.send(gop).is_ok();
        if !taken {
            // The thread is gone. It has said why, unless it crashed: a recording must not
            // end without a word then either.
            let _ = self.state.failure.set(STOPPED_UNEXPECTEDLY.into());
        }
        taken
    }

    /// Where the recording is written.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Why the recording has ended by itself, in words for the user. Never waits.
    pub fn failed(&self) -> Option<&str> {
        self.state.failure.get().map(String::as_str)
    }

    /// Waits until everything is written and hands over the file. On a slow drive that takes
    /// a while: call it on the thread of the save, not on the one that records.
    ///
    /// An error, whose text is for the user, means that there is no file to save from.
    pub fn finish(self) -> Result<FinishedSpill> {
        drop(self.pieces);
        let written = self.thread.join();
        let failure = self.state.failure.get().cloned();
        let file = written
            .map_err(|_| anyhow!(STOPPED_UNEXPECTEDLY))?
            .map_err(|e| e.context(failure.clone().unwrap_or_default()))?;
        Ok(FinishedSpill { file, failure })
    }
}

fn footage_bytes(gop: &GopChunk) -> u64 {
    let pictures = gop.video_packets.iter().map(|p| p.data.len());
    let sound = gop.audio_packets.iter().map(|p| p.data.len());
    pictures.chain(sound).sum::<usize>() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ring::tests::{make_gop, Folder};
    use crate::ring::{scan_spill_gops, GopSpillIter};
    use std::time::{Duration, Instant};

    fn piece(id: u64) -> Arc<GopChunk> {
        Arc::new(make_gop(id, false))
    }

    fn ids(path: &Path) -> Vec<u64> {
        GopSpillIter::open(path).unwrap().map(|gop| gop.unwrap().gop_id).collect()
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_recording_is_written_in_order_and_ready_to_be_saved() {
        let folder = Folder::new("spill_writer");
        let path = folder.file("new folder/manual_x.luma");
        let writer = SpillWriter::create(&path).unwrap();
        for id in 0..20 {
            // Shared with the ring, not copied.
            let gop = Arc::new(make_gop(id, id >= 12));
            assert!(writer.push(Arc::clone(&gop)));
        }
        let finished = writer.finish().unwrap();
        assert_eq!((finished.file.len(), finished.failure), (20, None));
        let parts: Vec<(usize, usize)> =
            finished.file.parts().iter().map(|part| (part.first_gop, part.gops)).collect();
        assert_eq!(parts, [(0, 12), (12, 8)]);
        assert_eq!(ids(finished.file.path()), (0..20).collect::<Vec<_>>());

        // Without a finish nothing is lost either.
        let path = folder.file("manual_y.luma");
        let writer = SpillWriter::create(&path).unwrap();
        (0..20).for_each(|id| assert!(writer.push(piece(id))));
        drop(writer);
        wait_until("the rest was not written", || {
            scan_spill_gops(&path).is_ok_and(|scan| scan.readable == 20)
        });
    }

    #[test]
    fn a_drive_that_stands_still_does_not_hold_up_the_recorder() {
        let folder = Folder::new("spill_slow");
        let path = folder.file("manual_x.luma");
        let (let_go, gate) = mpsc::channel::<()>();
        let mut standing = true;
        let room_for_three = 3 * footage_bytes(&piece(0));
        let writer = SpillWriter::start(&path, room_for_three, move |file, gop| {
            if standing {
                let _ = gate.recv();
                standing = false;
            }
            file.push_gop(gop)
        })
        .unwrap();

        let started = Instant::now();
        let taken: Vec<bool> = (0..6).map(|id| writer.push(piece(id))).collect();
        assert!(started.elapsed() < Duration::from_secs(5), "the recorder had to wait");
        assert_eq!(taken, [true, true, true, false, false, false]);
        let why = writer.failed().unwrap().to_string();
        assert_eq!(why, format!("{} is too slow for this recording.", drive_name(&path)));

        // The drive is back. The recording stays ended: with a hole in it, it would go on as
        // if nothing had happened.
        let_go.send(()).unwrap();
        wait_until("the pieces were not written", || writer.state.waiting_bytes.load(Ordering::Relaxed) == 0);
        assert!(!writer.push(piece(6)));
        let finished = writer.finish().unwrap();
        assert_eq!((finished.file.len(), finished.failure), (3, Some(why)));
        assert_eq!(ids(&path), [0, 1, 2]);
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_that_fails_ends_the_recording_and_keeps_what_was_written() {
        let folder = Folder::new("spill_failing");
        let path = folder.file("manual_x.luma");
        let writer = SpillWriter::start(&path, MAX_WAITING_BYTES, |file, gop| {
            // From the fourth piece on the drive takes no more data.
            let end = std::fs::metadata(file.path())?.len();
            let _broken = (gop.gop_id == 3)
                .then(|| crate::ring::tests::break_file(file.path(), end + 1000, 1_000_000));
            file.push_gop(gop)
        })
        .unwrap();
        for id in 0..5 {
            writer.push(piece(id));
        }
        wait_until("the failure was not noticed", || writer.failed().is_some());
        assert!(!writer.push(piece(5)));
        let finished = writer.finish().unwrap();
        assert!(finished.failure.unwrap().starts_with(&drive_name(&path)));
        assert_eq!(finished.file.len(), 3);
        // Whole pieces only: the file does not end in half a one.
        assert_eq!(ids(&path), [0, 1, 2]);
    }

    #[test]
    fn a_recording_that_cannot_even_begin_says_why() {
        let folder = Folder::new("spill_nowhere");
        std::fs::write(folder.file("not a folder"), b"").unwrap();
        let writer = SpillWriter::create(&folder.file("not a folder/manual_x.luma")).unwrap();
        wait_until("the failure was not noticed", || writer.failed().is_some());
        assert!(!writer.push(piece(0)));
        let why = writer.failed().unwrap().to_string();
        assert!(why.starts_with(&drive_name(&folder.file("manual_x.luma"))));
        assert_eq!(writer.finish().err().unwrap().to_string(), why);
    }

    #[test]
    fn a_recording_never_ends_without_a_word() {
        let folder = Folder::new("spill_crash");
        let path = folder.file("manual_x.luma");
        let writer = SpillWriter::start(&path, MAX_WAITING_BYTES, |file, gop| {
            assert_ne!(gop.gop_id, 1, "a mistake in the program, made on purpose here");
            file.push_gop(gop)
        })
        .unwrap();
        writer.push(piece(0));
        writer.push(piece(1));
        wait_until("the end was not noticed", || !writer.push(piece(2)));
        assert_eq!(writer.failed(), Some(STOPPED_UNEXPECTEDLY));
        assert_eq!(writer.finish().err().unwrap().to_string(), STOPPED_UNEXPECTEDLY);
        // What was written is still there, for the next start to find.
        assert_eq!(ids(&path), [0]);
    }
}
