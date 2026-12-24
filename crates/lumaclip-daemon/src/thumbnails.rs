//! The pictures on the clips' cards.
//!
//! One thread makes them, one at a time, the newest clip first. While a game is being
//! recorded and the Library is not on screen it waits: nobody is looking.

use anyhow::Result;
use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use lumaclip_core::{is_safe_id, ClipCatalog, ClipQuery, ClipRecord, LumaClipPaths};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What a finished picture is announced with.
pub type OnThumbnail = Box<dyn Fn(String, PathBuf) + Send + Sync>;

/// Asks for pictures. Every copy is the same queue; behind a `default()` one is nobody.
#[derive(Clone, Default)]
pub struct ThumbnailQueue(Option<Sender<Order>>);

enum Order {
    Make(String),
    FindMissing,
    LibraryVisible(bool),
}

impl ThumbnailQueue {
    /// Starts the thread, which first looks for pictures that are missing and ends with the
    /// last copy of the queue. `playing`: whether a game is being recorded. `make`: puts the
    /// picture of a clip into a file.
    pub(crate) fn start(
        paths: LumaClipPaths,
        playing: impl Fn() -> bool + Send + 'static,
        make: impl Fn(&ClipRecord, &Path) -> Result<()> + Send + 'static,
        on_ready: OnThumbnail,
    ) -> Self {
        let (orders, heard) = unbounded();
        let maker = Maker {
            paths,
            waiting: VecDeque::new(),
            library_visible: false,
            failures: HashMap::new(),
        };
        let thread = std::thread::Builder::new().name("lumaclip-pictures".into());
        if let Err(e) = thread.spawn(move || maker.run(&heard, playing, make, on_ready)) {
            tracing::error!("Nobody makes pictures for the clips: {e}");
        }
        Self(Some(orders))
    }

    fn send(&self, order: Order) {
        if let Some(orders) = &self.0 {
            let _ = orders.send(order);
        }
    }

    /// Make the picture of this clip (again), at its moment.
    pub fn request(&self, clip_id: &str) {
        self.send(Order::Make(clip_id.into()));
    }

    /// Pictures that are missing are made when the Library is on screen, also during a game.
    pub fn set_library_visible(&self, visible: bool) {
        self.send(Order::LibraryVisible(visible));
    }

    /// Asks for every clip that has no picture, or whose picture file is gone.
    pub fn request_missing(&self) {
        self.send(Order::FindMissing);
    }
}

/// How often a picture is tried until LumaClip is started again.
const MOST_FAILURES: u32 = 3;

/// How often to see whether the game is over while pictures wait for that.
const LOOK_AGAIN_AFTER: Duration = Duration::from_secs(5);

struct Maker {
    paths: LumaClipPaths,
    /// The next one first.
    waiting: VecDeque<String>,
    library_visible: bool,
    failures: HashMap<String, u32>,
}

impl Maker {
    fn run(
        mut self,
        orders: &Receiver<Order>,
        playing: impl Fn() -> bool,
        make: impl Fn(&ClipRecord, &Path) -> Result<()>,
        on_ready: OnThumbnail,
    ) {
        self.find_missing();
        loop {
            let wait = if self.waiting.is_empty() {
                Duration::MAX
            } else if self.library_visible || !playing() {
                Duration::ZERO
            } else {
                LOOK_AGAIN_AFTER
            };
            match orders.recv_timeout(wait) {
                Ok(order) => self.take(order),
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) if self.library_visible || !playing() => {
                    if let Some(id) = self.waiting.pop_front() {
                        self.make_one(&id, &make, &on_ready);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn take(&mut self, order: Order) {
        match order {
            Order::Make(id) => {
                self.waiting.retain(|other| *other != id);
                self.waiting.push_front(id);
            }
            Order::FindMissing => self.find_missing(),
            Order::LibraryVisible(visible) => {
                let opened = visible && !self.library_visible;
                self.library_visible = visible;
                if opened {
                    self.find_missing();
                }
            }
        }
    }

    /// Puts the clips without a picture behind the ones that wait already.
    fn find_missing(&mut self) {
        if !self.paths.db_file.is_file() {
            return; // no clip yet
        }
        let everything = ClipQuery::default(); // the newest first
        let clips = match ClipCatalog::open(&self.paths.db_file).and_then(|c| c.list_clips(&everything)) {
            Ok(clips) => clips,
            Err(e) => return tracing::warn!("Could not look for clips without a picture: {e:#}"),
        };
        let known: HashSet<String> = self.waiting.iter().cloned().collect();
        let has_picture = |clip: &ClipRecord| clip.thumbnail_path.as_ref().is_some_and(|p| p.is_file());
        let missing = clips.into_iter().filter(|clip| !has_picture(clip) && !known.contains(&clip.id));
        self.waiting.extend(missing.map(|clip| clip.id));
    }

    fn make_one(
        &mut self,
        id: &str,
        make: impl Fn(&ClipRecord, &Path) -> Result<()>,
        on_ready: &OnThumbnail,
    ) {
        let failures = self.failures.get(id).copied().unwrap_or(0);
        if failures >= MOST_FAILURES {
            return;
        }
        match picture_of(id, &self.paths, make) {
            Ok(Some(picture)) => {
                self.failures.remove(id);
                on_ready(id.into(), picture);
            }
            Ok(None) => {}
            Err(e) => {
                let times = failures + 1;
                tracing::warn!("No picture for the clip {id}, try {times} of {MOST_FAILURES}: {e:#}");
                self.failures.insert(id.into(), times);
            }
        }
    }
}

/// Makes the picture and enters it into the library. `None`: the clip is not there (any
/// more), or its file cannot be reached now.
fn picture_of(
    id: &str,
    paths: &LumaClipPaths,
    make: impl Fn(&ClipRecord, &Path) -> Result<()>,
) -> Result<Option<PathBuf>> {
    let library = ClipCatalog::open(&paths.db_file)?;
    // One that is on its way to the Recycle Bin is not in the library any more.
    let clip = library.get_clip(id)?.filter(|clip| is_safe_id(id) && clip.file_path.is_file());
    let Some(clip) = clip else { return Ok(None) };
    let picture = paths.thumbnails_dir.join(format!("{id}.webp"));
    make(&clip, &picture)?;
    if library.get_clip(id)?.is_none() {
        let _ = std::fs::remove_file(&picture);
        return Ok(None);
    }
    library.update_thumbnail_path(id, Some(&picture))?;
    Ok(Some(picture))
}

/// Where in the clip its picture is from. One that was chosen by hand is meant exactly. Else it
/// is a second before the moment: the key is pressed when the thing has happened.
pub(crate) fn picture_time(clip: &ClipRecord) -> u64 {
    let before = if clip.moment_ms.is_some() { 0 } else { 1_000 };
    clip.moment().saturating_sub(before)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use chrono::Utc;
    use lumaclip_core::{HighlightMarker, MarkerKind};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    struct Folder(PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A library with these clips, the first one being the newest.
    fn library(clips: &[&str]) -> (Folder, LumaClipPaths) {
        let root = std::env::temp_dir().join(format!("lumaclip_pictures_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("thumbs")).unwrap();
        let paths = LumaClipPaths {
            config_dir: root.clone(),
            data_dir: root.clone(),
            cache_dir: root.clone(),
            default_clips_dir: root.clone(),
            config_file: root.join("config.toml"),
            db_file: root.join("clips.db"),
            ring_file: root.join("ring.luma"),
            thumbnails_dir: root.join("thumbs"),
            previews_dir: root.join("previews"),
        };
        let library = ClipCatalog::open(&paths.db_file).unwrap();
        for (age, id) in clips.iter().enumerate() {
            let clip = ClipRecord {
                id: id.to_string(),
                file_path: root.join(format!("{id}.mp4")),
                created_at: Utc::now() - chrono::Duration::minutes(age as i64),
                duration_ms: 60_000,
                ..Default::default()
            };
            std::fs::write(&clip.file_path, b"film").unwrap();
            library.insert_clip(&clip).unwrap();
        }
        (Folder(root), paths)
    }

    /// The queue, whether a game is on, and the pictures it has announced. Clips whose name
    /// begins with "bad" cannot be made one of.
    fn queue(
        paths: &LumaClipPaths,
        game: bool,
    ) -> (ThumbnailQueue, Arc<AtomicBool>, Receiver<String>, Receiver<String>) {
        let playing = Arc::new(AtomicBool::new(game));
        let is_playing = Arc::clone(&playing);
        let (tried, tries) = unbounded();
        let (made, pictures) = unbounded();
        let make = move |clip: &ClipRecord, picture: &Path| {
            tried.send(clip.id.clone()).unwrap();
            if clip.id.starts_with("bad") {
                return Err(anyhow!("cannot be decoded"));
            }
            Ok(std::fs::write(picture, b"picture")?)
        };
        let queue = ThumbnailQueue::start(
            paths.clone(),
            move || is_playing.load(Ordering::SeqCst),
            make,
            Box::new(move |id, _| made.send(id).unwrap()),
        );
        (queue, playing, tries, pictures)
    }

    fn next(from: &Receiver<String>) -> String {
        from.recv_timeout(Duration::from_secs(20)).expect("a picture is made")
    }

    #[test]
    fn the_newest_clip_comes_first_and_what_is_missing_after_it() {
        let (_folder, paths) = library(&["new", "older", "oldest"]);
        let with_picture = paths.thumbnails_dir.join("older.webp");
        std::fs::write(&with_picture, b"picture").unwrap();
        let library = ClipCatalog::open(&paths.db_file).unwrap();
        library.update_thumbnail_path("older", Some(&with_picture)).unwrap();

        let (queue, playing, _tries, pictures) = queue(&paths, true);
        // Made again, because its moment was changed.
        queue.request("older");
        queue.request("oldest");
        assert!(pictures.recv_timeout(Duration::from_millis(300)).is_err(), "a game is on");
        // The game is over; any word wakes the thread at once.
        playing.store(false, Ordering::SeqCst);
        queue.request_missing();
        let order: Vec<String> = (0..3).map(|_| next(&pictures)).collect();
        assert_eq!(order, ["oldest", "older", "new"]);
        assert!(library.list_clips(&ClipQuery::default()).unwrap().iter().all(|clip| {
            clip.thumbnail_path.as_ref().is_some_and(|picture| picture.is_file())
        }));

        // One whose file was deleted is missing like one that was never made.
        std::fs::remove_file(paths.thumbnails_dir.join("new.webp")).unwrap();
        queue.request_missing();
        assert_eq!(next(&pictures), "new");
    }

    #[test]
    fn during_a_game_pictures_are_made_only_for_a_library_on_screen() {
        let (_folder, paths) = library(&["a", "b"]);
        let (queue, _playing, tries, pictures) = queue(&paths, true);
        assert!(tries.recv_timeout(Duration::from_millis(300)).is_err());
        queue.set_library_visible(true);
        assert_eq!((next(&pictures), next(&pictures)), ("a".into(), "b".into()));
        queue.set_library_visible(false);
        queue.request("a");
        // That it was not on screen any more was heard before the request.
        assert!(pictures.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn a_picture_that_fails_is_tried_three_times_and_holds_up_no_other() {
        let (_folder, paths) = library(&["bad", "good"]);
        let (queue, _playing, tries, _pictures) = queue(&paths, false);
        assert_eq!([next(&tries), next(&tries)], ["bad", "good"]);
        for _ in 1..MOST_FAILURES {
            queue.request("bad");
            assert_eq!(next(&tries), "bad");
        }
        // From here on only a new start gives it another try.
        for _ in 0..3 {
            queue.request("bad");
            queue.request("good");
            assert_eq!(next(&tries), "good");
        }
        drop(queue);
        assert!(tries.iter().all(|id| id == "good"));
    }

    #[test]
    fn a_clip_that_is_deleted_meanwhile_gets_no_picture() {
        let (_folder, paths) = library(&["gone", "stays"]);
        let library = ClipCatalog::open(&paths.db_file).unwrap();
        let delete = |clip: &ClipRecord, picture: &Path| {
            std::fs::write(picture, b"picture")?;
            library.remove_entry(&clip.id)?;
            Ok(())
        };
        assert_eq!(picture_of("gone", &paths, delete).unwrap(), None);
        assert!(!paths.thumbnails_dir.join("gone.webp").exists());
        // Its film cannot be reached: its drive is away. No failure, and nothing is made.
        std::fs::remove_file(paths.data_dir.join("stays.mp4")).unwrap();
        assert_eq!(picture_of("stays", &paths, |_, _| panic!("not without the film")).unwrap(), None);
    }

    #[test]
    fn the_picture_shows_what_led_up_to_a_mark_and_exactly_what_was_chosen_by_hand() {
        let marked = |timestamp_ms| {
            let kind = MarkerKind::ManualPin;
            let mark = HighlightMarker { id: "mark".into(), timestamp_ms, kind, label: None };
            ClipRecord { duration_ms: 60_000, markers: vec![mark], ..Default::default() }
        };
        assert_eq!(picture_time(&marked(30_000)), 29_000);
        assert_eq!(picture_time(&marked(400)), 0);
        assert_eq!(picture_time(&ClipRecord { moment_ms: Some(12_000), ..marked(30_000) }), 12_000);
    }
}
