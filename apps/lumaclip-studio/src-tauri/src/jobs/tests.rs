//! From the request to the file, with stand-ins for the graphics card, the clipboard and
//! Discord. What only cuts is done by a real FFmpeg; without one on this computer those
//! tests pass without looking at anything.

use super::desk::Outside;
use super::*;
use crate::commands::editor::{make_of, Slow};
use chrono::Utc;
use lumaclip_core::{ClipsInUse, HdrLightStats, MarkerKind};
use lumaclip_export::shrink::{ShrinkRequest, ShrinkResult};
use lumaclip_export::stitch::{StitchRequest, StitchResult, StitchTier};
use lumaclip_export::{run_export_cancellable, CutRangeMs, ExportMode, ExportRequest};
use lumaclip_upload::{DiscordError, Posted, Sending};
use serde_json::json;
use std::collections::VecDeque;
use std::os::windows::fs::OpenOptionsExt;
use std::process::Command;
use std::sync::atomic::AtomicU32;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

const ADDRESS: &str = "https://discord.com/api/webhooks/123/top-secret";

/// Everything outside of the jobs, as the test wants it.
#[derive(Default)]
struct World {
    config: Mutex<AppConfig>,
    /// What happens while a file is being made.
    meanwhile: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Exports and shrinks go on until they are stopped.
    is_slow: AtomicBool,
    /// The copies for Discord that were made.
    copies_made: Mutex<Vec<ExportRequest>>,
    clipboard: Mutex<Vec<PathBuf>>,
    clipboard_is_taken: AtomicBool,
    clipboard_number: AtomicU32,
    channel_is_gone: AtomicBool,
    /// How the next posts end; those after them work.
    answers: Mutex<VecDeque<DiscordError>>,
    posts: Mutex<Vec<(PathBuf, String)>>,
    pictures: Mutex<Vec<String>>,
    stitch_requests: Mutex<Vec<StitchRequest>>,
    stitch_tier: Mutex<Option<StitchTier>>,
    stitch_durations_ms: Mutex<Option<Vec<u64>>>,
    stitch_error: Mutex<Option<String>>,
    stitch_tonemap_fallback: AtomicBool,
    removed_originals: Mutex<Vec<PathBuf>>,
    remove_results: Mutex<VecDeque<anyhow::Result<bool>>>,
    library_changes: AtomicU32,
}

impl World {
    /// Something is being made: the file is there, and half of it is written.
    fn begin(&self, output: &Path, cancel: &AtomicBool) -> anyhow::Result<()> {
        if let Some(meanwhile) = self.meanwhile.lock().unwrap().take() {
            meanwhile();
        }
        std::fs::write(output, "half")?;
        while self.is_slow.load(Ordering::Relaxed) {
            anyhow::ensure!(!cancel.load(Ordering::Relaxed), "Export cancelled");
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    /// Something that has nothing to do with LumaClip.
    fn somebody_copies(&self) {
        self.clipboard.lock().unwrap().clear();
        self.clipboard_number.fetch_add(1, Ordering::Relaxed);
    }
}

impl Outside for Arc<World> {
    fn config(&self) -> AppConfig {
        self.config.lock().unwrap().clone()
    }

    fn has_av1(&self) -> bool {
        false
    }

    fn export(
        &self,
        request: &ExportRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32),
    ) -> anyhow::Result<ExportResult> {
        if !matches!(request.mode, ExportMode::DiscordAutoFit { .. }) {
            if let Some(meanwhile) = self.meanwhile.lock().unwrap().take() {
                meanwhile();
            }
            return run_export_cancellable(request, cancel, progress);
        }
        self.begin(&request.output_path, cancel)?;
        progress(0.5);
        let copy = format!("{} to {} of {}", request.start_ms, request.end_ms, request.input_path.display());
        std::fs::write(&request.output_path, &copy)?;
        self.copies_made.lock().unwrap().push(request.clone());
        Ok(ExportResult {
            output_path: request.output_path.clone(),
            file_size_bytes: copy.len() as u64,
            duration_ms: request.end_ms - request.start_ms,
            kept_segments_ms: vec![(request.start_ms, request.end_ms)],
            hidden_lead_ms: 0,
            speed: 1.0,
            video_stream_copied: false,
            tonemap_cpu_fallback: false,
            video_encoder: Some("h264_nvenc".into()),
        })
    }

    /// Half the size. A clip that is named "tiny" stays as it is.
    fn shrink(
        &self,
        request: &ShrinkRequest,
        cancel: &AtomicBool,
        _: &mut dyn FnMut(f32),
    ) -> anyhow::Result<ShrinkResult> {
        let source_bytes = std::fs::metadata(&request.input_path)?.len();
        let written = !request.input_path.ends_with("tiny.mp4");
        self.begin(&request.output_path, cancel)?;
        match written {
            true => std::fs::write(&request.output_path, vec![1; source_bytes as usize / 2])?,
            false => std::fs::remove_file(&request.output_path)?,
        }
        Ok(ShrinkResult {
            written,
            note: (!written).then(|| "It is small already.".into()),
            source_bytes,
            file_size_bytes: if written { source_bytes / 2 } else { source_bytes },
            duration_ms: 0,
            video_encoder: "hevc_nvenc".into(),
            encodes: 1,
        })
    }

    fn clipboard_number(&self) -> u32 {
        self.clipboard_number.load(Ordering::Relaxed)
    }

    fn put_on_clipboard(&self, files: &[&Path], may: &dyn Fn(u32) -> bool) -> anyhow::Result<Option<(u32, u32)>> {
        anyhow::ensure!(files.iter().all(|file| file.is_file()), "a file is not there");
        anyhow::ensure!(!self.clipboard_is_taken.load(Ordering::Relaxed), "OpenClipboard failed");
        let before = self.clipboard_number();
        if !may(before) {
            return Ok(None);
        }
        *self.clipboard.lock().unwrap() = files.iter().map(|file| file.to_path_buf()).collect();
        if before != 0 {
            // Emptying it counts as well.
            self.clipboard_number.fetch_add(2, Ordering::Relaxed);
        }
        Ok(Some((before, self.clipboard_number())))
    }

    fn address_of(&self, channel_id: &str) -> anyhow::Result<Option<String>> {
        assert_eq!(channel_id, "clips");
        Ok(Some(ADDRESS.into()))
    }

    fn server_of(&self, address: &str, _: &AtomicBool) -> Result<Option<String>, DiscordError> {
        assert_eq!(address, ADDRESS);
        match self.channel_is_gone.load(Ordering::Relaxed) {
            true => Err(DiscordError::AddressGone),
            false => Ok(Some("1".into())),
        }
    }

    fn post(
        &self,
        address: &str,
        file: &Path,
        text: &str,
        _: &AtomicBool,
        tell: &mut dyn FnMut(Sending),
    ) -> Result<Posted, DiscordError> {
        assert_eq!(address, ADDRESS);
        assert!(file.is_file());
        tell(Sending::Bytes { sent: 3 << 20, of: (17 << 20) + 5 });
        if let Some(answer) = self.answers.lock().unwrap().pop_front() {
            return Err(answer);
        }
        let mut posts = self.posts.lock().unwrap();
        posts.push((file.to_path_buf(), text.into()));
        Ok(Posted { channel_id: Some("2".into()), message_id: Some(posts.len().to_string()) })
    }

    fn ask_for_picture(&self, clip_id: &str) {
        self.pictures.lock().unwrap().push(clip_id.into());
    }

    fn stitch(
        &self,
        request: &StitchRequest,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(f32),
    ) -> anyhow::Result<StitchResult> {
        self.stitch_requests.lock().unwrap().push(request.clone());
        let tmp_output = request.output_path.with_extension("tmp.mp4");
        self.begin(&tmp_output, cancel)?;
        progress(0.5);
        if let Some(msg) = self.stitch_error.lock().unwrap().take() {
            let _ = std::fs::remove_file(&tmp_output);
            return Err(anyhow::anyhow!(msg));
        }
        let bytes = b"stitched-mp4-data";
        std::fs::write(&request.output_path, bytes)?;
        let _ = std::fs::remove_file(&tmp_output);
        let input_durations_ms = self
            .stitch_durations_ms
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| vec![10_000; request.inputs.len()]);
        let duration_ms: u64 = input_durations_ms.iter().sum();
        let tier = self
            .stitch_tier
            .lock()
            .unwrap()
            .unwrap_or(StitchTier::LosslessCopy);
        let first = &request.inputs[0];
        Ok(StitchResult {
            output_path: request.output_path.clone(),
            file_size_bytes: bytes.len() as u64,
            duration_ms,
            width: first.width,
            height: first.height,
            fps: first.fps,
            codec: first.codec,
            is_hdr: first.is_hdr,
            tracks: first.tracks.clone(),
            tier,
            input_durations_ms,
            tonemap_cpu_fallback: self.stitch_tonemap_fallback.load(Ordering::Relaxed),
        })
    }

    fn remove_original_file(&self, path: &Path) -> anyhow::Result<bool> {
        self.removed_originals.lock().unwrap().push(path.to_path_buf());
        match self.remove_results.lock().unwrap().pop_front() {
            Some(Ok(recycled)) => {
                std::fs::remove_file(path)?;
                Ok(recycled)
            }
            Some(Err(err)) => Err(err),
            None => {
                std::fs::remove_file(path)?;
                Ok(true)
            }
        }
    }

    fn library_changed(&self) {
        self.library_changes.fetch_add(1, Ordering::Relaxed);
    }
}

/// LumaClip with a home of its own for one test, and without a window.
struct Bench {
    paths: LumaClipPaths,
    world: Arc<World>,
    /// The connection that the rest of the program uses, too.
    db: Arc<Mutex<ClipCatalog>>,
    desk: Arc<Desk>,
    queue: Arc<Queue>,
    told: Receiver<JobInfo>,
    /// The last one: Windows keeps a folder as long as somebody has the catalogue open.
    _home: Home,
}

impl Drop for Bench {
    fn drop(&mut self) {
        self.queue.close();
    }
}

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        // The thread of the queue lets go of the catalogue a moment after its last job.
        let start = Instant::now();
        while std::fs::remove_dir_all(&self.0).is_err() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(std::thread::panicking() || !self.0.exists(), "a test leaves its folder behind");
    }
}

impl Bench {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("lumaclip_work_{}", Uuid::new_v4()));
        for dir in ["LumaClip", "pictures", "previews"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let paths = LumaClipPaths {
            config_dir: root.clone(),
            data_dir: root.clone(),
            cache_dir: root.clone(),
            default_clips_dir: root.join("LumaClip"),
            config_file: root.join("config.toml"),
            db_file: root.join("clips.db"),
            ring_file: root.join("ring.luma"),
            thumbnails_dir: root.join("pictures"),
            previews_dir: root.join("previews"),
        };
        let mut config = AppConfig::default_with_clips_dir(paths.default_clips_dir.clone());
        let channel_in_settings = DiscordWebhookTarget { id: "clips".into(), name: "clips".into(), has_secret: true };
        config.upload.discord_webhooks.push(channel_in_settings);
        config.save(&paths.config_file).unwrap();
        let clipboard_number = AtomicU32::new(10);
        let world = Arc::new(World { config: Mutex::new(config), clipboard_number, ..Default::default() });
        let db = Arc::new(Mutex::new(ClipCatalog::open(&paths.db_file).unwrap()));
        let desk = Arc::new(Desk::new(paths.clone(), Arc::clone(&db), Box::new(Arc::clone(&world))));
        let (tx, told) = channel();
        let tx = Mutex::new(tx);
        let queue = Queue::new(ClipsInUse::default(), move |job| {
            let _ = tx.lock().unwrap().send(job.clone());
        });
        std::fs::create_dir_all(resolve_storage_layout(&paths.default_clips_dir).clips_dir).unwrap();
        Self { paths, world, db, desk, queue, told, _home: Home(root) }
    }

    fn clips_dir(&self) -> PathBuf {
        resolve_storage_layout(&self.paths.default_clips_dir).clips_dir
    }

    fn exports_dir(&self) -> PathBuf {
        resolve_storage_layout(&self.paths.default_clips_dir).exports_dir
    }

    /// As if nobody had used the first copy on the list for years. Gives the folder.
    fn first_copy_is_old(&self) -> PathBuf {
        let folder = self.exports_dir().join("For Discord");
        let list = folder.join(".copies.json");
        let mut copies: serde_json::Value = serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
        copies[0]["used_ms"] = json!(1);
        std::fs::write(&list, copies.to_string()).unwrap();
        folder
    }

    fn catalogue(&self) -> ClipCatalog {
        ClipCatalog::open(&self.paths.db_file).unwrap()
    }

    fn read(&self, id: &str) -> ClipRecord {
        self.catalogue().get_clip(id).unwrap().unwrap()
    }

    /// Enters a clip whose file is there, with a picture, a pin at 3 s and the moment at 4 s.
    fn enter(&self, id: &str, secs: u64) -> ClipRecord {
        let file_path = self.clips_dir().join(format!("{id}.mp4"));
        let picture = self.paths.thumbnails_dir.join(format!("{id}.webp"));
        std::fs::write(&picture, "picture").unwrap();
        std::fs::create_dir_all(self.paths.previews_dir.join(id)).unwrap();
        let track = |index, name: &str| AudioTrackMeta { index, name: name.into(), sample_rate: 48_000, channels: 2 };
        let clip = ClipRecord {
            id: id.into(),
            title: format!("The {id}"),
            game_name: "Hades II".into(),
            file_size_bytes: std::fs::metadata(&file_path).unwrap().len(),
            file_path,
            thumbnail_path: Some(picture),
            created_at: Utc::now(),
            recorded_at: Some("2026-12-25T20:04:05Z".parse().unwrap()),
            duration_ms: secs * 1000,
            width: 320,
            height: 180,
            fps: 30,
            starred: true,
            tracks: vec![track(0, "Game"), track(1, "Microphone")],
            markers: vec![HighlightMarker {
                id: "pin".into(),
                timestamp_ms: 3_000,
                kind: MarkerKind::ManualPin,
                label: None,
            }],
            moment_ms: Some(4_000),
            ..Default::default()
        };
        self.catalogue().insert_clip(&clip).unwrap();
        self.read(id)
    }

    /// A clip whose file is no video: for the jobs that a stand-in does.
    fn clip(&self, id: &str) -> ClipRecord {
        std::fs::write(self.clips_dir().join(format!("{id}.mp4")), format!("the recording of {id}")).unwrap();
        self.enter(id, 10)
    }

    /// A real one of ten seconds with two sound tracks. `None`: no FFmpeg here.
    fn film(&self, id: &str) -> Option<ClipRecord> {
        let ffmpeg = resolve_ffmpeg_binary(None).ok()?;
        let made = Command::new(ffmpeg)
            .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=30:duration=10"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=10"])
            .args(["-f", "lavfi", "-i", "sine=frequency=880:duration=10"])
            .args(["-map", "0", "-map", "1", "-map", "2", "-c:v", "mpeg4", "-g", "30", "-c:a", "aac"])
            .arg(self.clips_dir().join(format!("{id}.mp4")))
            .status();
        if !made.is_ok_and(|status| status.success()) {
            eprintln!("skipping: ffmpeg not found");
            return None;
        }
        Some(self.enter(id, 10))
    }

    /// The same for a job that encodes. `None` as well where no NVIDIA card can do that.
    fn film_to_encode(&self, id: &str) -> Option<ClipRecord> {
        let clip = self.film(id)?;
        let made = Command::new(resolve_ffmpeg_binary(None).ok()?)
            .args(["-loglevel", "quiet", "-f", "lavfi", "-i", "testsrc2=size=320x180:duration=0.1"])
            .args(["-c:v", "h264_nvenc", "-f", "null", "-"])
            .status();
        if !made.is_ok_and(|status| status.success()) {
            eprintln!("skipping: no NVIDIA encoder");
            return None;
        }
        Some(clip)
    }

    fn ask(&self, request: JobRequest) -> Result<String, String> {
        Ok(self.queue.add(new_job(&self.desk, request)?)?.id)
    }

    /// Waits until the job is over. Nothing that is told on the way gives the address away.
    fn end(&self, id: &str) -> JobInfo {
        loop {
            let job = self.told.recv_timeout(Duration::from_secs(30)).expect("nothing more was told");
            assert!(!serde_json::to_string(&job).unwrap().contains("secret"));
            if job.id == id && !matches!(job.state, JobState::Waiting | JobState::Running) {
                return job;
            }
        }
    }

    fn run(&self, request: JobRequest) -> JobInfo {
        let id = self.ask(request).unwrap();
        self.end(&id)
    }

    fn done(&self, request: JobRequest) -> JobResult {
        let job = self.run(request);
        assert_eq!(job.state, JobState::Done, "{:?}", job.error);
        job.result.unwrap()
    }

    fn failed(&self, request: JobRequest) -> JobInfo {
        let job = self.run(request);
        assert_eq!(job.state, JobState::Failed);
        job
    }
}

/// The names of the files in a folder; none when there is no folder.
fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The second to the ninth second of a clip, without the sixth, and without its microphone.
fn an_edit(clip: &ClipRecord) -> ClipEdit {
    let track = |track_index, muted| TrackMixSetting { track_index, muted, gain: 1.0, noise_reduction: false };
    ClipEdit {
        v: 1,
        start_ms: 2_000,
        end_ms: 9_000,
        options: EditOptions { cut_ranges: vec![CutRangeMs { start_ms: 5_000, end_ms: 6_000 }], ..Default::default() },
        tracks: vec![track(0, false), track(1, true)],
        even_loudness: false,
        tone: ToneMapParams::default(),
        stamp: Some(EditStamp { file_size_bytes: clip.file_size_bytes, duration_ms: clip.duration_ms }),
    }
}

fn copy(clip_ids: &[&str]) -> JobRequest {
    let clip_ids = clip_ids.iter().map(|id| id.to_string()).collect();
    JobRequest::CopyForDiscord { clip_ids, last_secs: None, edit: None, limit_mb: None }
}

fn post(clip_ids: &[&str], caption: &str) -> JobRequest {
    JobRequest::PostToChannel {
        clip_ids: clip_ids.iter().map(|id| id.to_string()).collect(),
        last_secs: None,
        edit: None,
        limit_mb: None,
        webhook_id: "clips".into(),
        caption: caption.into(),
    }
}

fn shrink(clip_ids: &[&str]) -> JobRequest {
    let clip_ids = clip_ids.iter().map(|id| id.to_string()).collect();
    JobRequest::Shrink { clip_ids, strength: ShrinkStrength::Strong }
}

fn near(ms: u64, wanted: u64) -> bool {
    ms.abs_diff(wanted) <= 80
}

#[test]
fn a_copy_for_discord_is_on_the_clipboard_under_the_name_of_the_clip() {
    let bench = Bench::new();
    bench.clip("escape");
    let done = bench.done(copy(&["escape"]));
    let file = bench.exports_dir().join("For Discord").join("The escape.mp4");
    assert!(done.copied);
    assert_eq!(done.paths, [file.to_string_lossy()]);
    assert_eq!(*bench.world.clipboard.lock().unwrap(), [file.clone()]);
    assert_eq!(done.file_size_bytes, std::fs::metadata(&file).unwrap().len());
    assert!(bench.desk.has_made(&file));

    // Once more: the copy that is there. Another length or size is another copy.
    assert_eq!(bench.done(copy(&["escape"])).paths, done.paths);
    assert_eq!(bench.world.copies_made.lock().unwrap().len(), 1);
    let last = |last_secs, limit_mb| JobRequest::CopyForDiscord {
        clip_ids: vec!["escape".into()],
        last_secs: Some(last_secs),
        edit: None,
        limit_mb,
    };
    bench.done(last(5, None));
    bench.done(last(5, Some(50)));
    let made: Vec<(u64, u64)> =
        bench.world.copies_made.lock().unwrap().iter().map(|r| (r.start_ms, r.end_ms)).collect();
    assert_eq!(made, [(0, 10_000), (5_000, 10_000), (5_000, 10_000)]);
    // As long as the clip or longer is the whole clip, which is there.
    bench.done(last(15, None));
    assert_eq!(bench.world.copies_made.lock().unwrap().len(), 3);
}

#[test]
fn one_of_several_that_cannot_be_copied_does_not_keep_the_others_back() {
    let bench = Bench::new();
    for id in ["a", "b", "c"] {
        bench.clip(id);
    }
    std::fs::remove_file(bench.read("b").file_path).unwrap();
    let done = bench.done(copy(&["a", "b", "c"]));
    assert_eq!(bench.world.clipboard.lock().unwrap().len(), 2);
    assert_eq!(done.notes, ["1 of 3 could not be made: The video of \"The b\" is not there any more."]);

    std::fs::remove_file(bench.read("a").file_path).unwrap();
    let job = bench.failed(copy(&["a", "b"]));
    assert_eq!(job.error.unwrap(), "None of the 2 worked. The video of \"The a\" is not there any more.");
    assert!(job.can_retry);
}

#[test]
fn a_clipboard_that_is_taken_does_not_lose_the_copy() {
    let bench = Bench::new();
    bench.clip("escape");
    bench.world.clipboard_is_taken.store(true, Ordering::Relaxed);
    let done = bench.done(copy(&["escape"]));
    assert!(!done.copied && Path::new(&done.paths[0]).is_file());
    assert_eq!(done.notes, ["Another program is using the clipboard."]);
    bench.world.clipboard_is_taken.store(false, Ordering::Relaxed);
    assert!(bench.done(copy(&["escape"])).copied);
    assert_eq!(bench.world.copies_made.lock().unwrap().len(), 1);
}

#[test]
fn what_somebody_copied_since_the_press_stays_on_the_clipboard() {
    let bench = Bench::new();
    bench.clip("escape");
    let somebody_copies = || {
        let world = Arc::clone(&bench.world);
        Box::new(move || world.somebody_copies())
    };
    bench.world.meanwhile.lock().unwrap().replace(somebody_copies());
    let done = bench.done(copy(&["escape"]));
    assert_eq!((done.copied, done.notes), (false, vec!["You copied something else meanwhile.".to_string()]));
    assert!(bench.world.clipboard.lock().unwrap().is_empty() && Path::new(&done.paths[0]).is_file());
    // Asking for it once more is a new press.
    assert!(bench.done(copy(&["escape"])).copied);
    assert_eq!(bench.world.copies_made.lock().unwrap().len(), 1);

    // Also while it is being made, and to try it again.
    bench.clip("boss");
    bench.world.is_slow.store(true, Ordering::Relaxed);
    let id = bench.ask(copy(&["boss"])).unwrap();
    bench.world.somebody_copies();
    assert_eq!(bench.ask(copy(&["boss"])).unwrap(), id);
    bench.world.is_slow.store(false, Ordering::Relaxed);
    assert!(bench.end(&id).result.unwrap().copied);
    let away = bench.read("escape").file_path;
    std::fs::rename(&away, away.with_extension("away")).unwrap();
    let last = JobRequest::CopyForDiscord {
        clip_ids: vec!["escape".into()],
        last_secs: Some(5),
        edit: None,
        limit_mb: None,
    };
    let id = bench.failed(last).id;
    std::fs::rename(away.with_extension("away"), &away).unwrap();
    bench.world.somebody_copies();
    bench.queue.retry(&id).unwrap();
    assert!(bench.end(&id).result.unwrap().copied);
}

#[test]
fn copies_of_other_jobs_are_nothing_that_somebody_copied() {
    let bench = Bench::new();
    let files = ["a", "b"].map(|id| bench.clip(id).file_path);
    let put = |n: usize, since| bench.desk.put_on_clipboard(&[&files[n]], since).unwrap();
    let pressed = bench.desk.clipboard_number();
    assert!(put(0, pressed) && put(1, pressed), "both were asked for before the first was there");
    let later = bench.desk.clipboard_number();
    bench.world.somebody_copies();
    assert!(!put(0, pressed) && !put(0, later));
    assert!(put(0, bench.desk.clipboard_number()));
    assert!(!put(1, pressed), "it does not become ours by that");
    // Windows does not say.
    assert!(put(1, 0));
    bench.world.clipboard_number.store(0, Ordering::Relaxed);
    assert!(put(0, pressed));
}

#[test]
fn a_copy_stays_where_it_was_made_when_another_clips_folder_is_chosen_meanwhile() {
    let bench = Bench::new();
    bench.clip("a");
    bench.clip("b");
    let elsewhere = bench.paths.data_dir.join("elsewhere");
    let choose_elsewhere = {
        let (world, clips_dir) = (Arc::clone(&bench.world), elsewhere.clone());
        move || world.config.lock().unwrap().buffer.clips_dir = clips_dir
    };
    bench.world.meanwhile.lock().unwrap().replace(Box::new(choose_elsewhere));
    let done = bench.done(copy(&["a", "b"]));
    let new_folder = resolve_storage_layout(&elsewhere).exports_dir;
    let files = [&bench.exports_dir(), &new_folder].map(|exports| exports.join("For Discord"));
    let files = [files[0].join("The a.mp4"), files[1].join("The b.mp4")];
    assert!(done.copied && files.iter().all(|file| file.is_file()));
    assert_eq!(*bench.world.clipboard.lock().unwrap(), files);
    assert_eq!(done.paths, files.map(|file| file.to_string_lossy().into_owned()));
}

#[test]
fn a_copy_that_is_gone_again_is_not_called_copied() {
    let bench = Bench::new();
    bench.clip("a");
    bench.clip("b");
    bench.done(copy(&["a"]));
    let first = bench.exports_dir().join("For Discord").join("The a.mp4");
    let take_away = {
        let first = first.clone();
        move || std::fs::remove_file(first).unwrap()
    };
    bench.world.meanwhile.lock().unwrap().replace(Box::new(take_away));
    let job = bench.failed(copy(&["a", "b"]));
    assert_eq!(job.error.as_deref(), Some("A finished copy is not in its folder any more. Try again."));
    bench.queue.retry(&job.id).unwrap();
    assert!(bench.end(&job.id).result.unwrap().copied && first.is_file());
    // The one that was there is not made again.
    assert_eq!(bench.world.copies_made.lock().unwrap().len(), 3);
}

#[test]
fn a_job_that_is_stopped_leaves_no_file_behind() {
    let bench = Bench::new();
    let clip = bench.clip("escape");
    bench.world.is_slow.store(true, Ordering::Relaxed);
    for request in [copy(&["escape"]), post(&["escape"], ""), shrink(&["escape"])] {
        let id = bench.ask(request).unwrap();
        // Its half file is there.
        while bench.told.recv_timeout(Duration::from_secs(10)).unwrap().stage != "Starting" {}
        std::thread::sleep(Duration::from_millis(100));
        bench.queue.cancel(&id).unwrap();
        assert_eq!(bench.end(&id).state, JobState::Cancelled);
        assert!(names(&bench.exports_dir().join("For Discord")).is_empty());
        assert_eq!(names(&bench.clips_dir()), ["escape.mp4"]);
    }
    assert_eq!(std::fs::read_to_string(clip.file_path).unwrap(), "the recording of escape");
    assert!(bench.world.posts.lock().unwrap().is_empty());
}

#[test]
fn a_post_has_exactly_the_text_and_its_message_is_kept_with_the_clip() {
    let bench = Bench::new();
    bench.clip("escape");
    let done = bench.done(post(&["escape"], "  look *here*\n@everyone "));
    assert_eq!(bench.world.posts.lock().unwrap()[0].1, "  look *here*\n@everyone ");
    let link = "https://discord.com/channels/1/2/1";
    assert_eq!(done.link.as_deref(), Some(link));
    assert_eq!(done.clip.unwrap().uploads[0].url, link);
    assert_eq!(bench.read("escape").uploads.len(), 1);
}

#[test]
fn a_post_that_failed_is_sent_again_without_making_the_copy_again() {
    let bench = Bench::new();
    bench.clip("a");
    bench.clip("b");
    let no_connection = || DiscordError::NoConnection("nobody there".into());
    bench.world.answers.lock().unwrap().push_back(no_connection());
    let job = bench.failed(post(&["a", "b"], "two"));
    assert!(job.can_retry && job.error.unwrap().contains("internet"));
    assert!(bench.world.posts.lock().unwrap().is_empty());

    // The first arrives now, the second does not.
    bench.world.meanwhile.lock().unwrap().replace(Box::new({
        let world = Arc::clone(&bench.world);
        move || world.answers.lock().unwrap().push_back(DiscordError::NoConnection("gone".into()))
    }));
    bench.queue.retry(&job.id).unwrap();
    assert_eq!(bench.end(&job.id).state, JobState::Failed);
    bench.queue.retry(&job.id).unwrap();
    assert_eq!(bench.end(&job.id).state, JobState::Done);
    let texts: Vec<String> = bench.world.posts.lock().unwrap().iter().map(|post| post.1.clone()).collect();
    assert_eq!(texts, ["two", ""], "each clip once, the text above the first");
    assert_eq!(bench.world.copies_made.lock().unwrap().len(), 2);
}

#[test]
fn a_post_that_may_have_arrived_is_only_sent_again_when_somebody_posts_it_again() {
    let bench = Bench::new();
    bench.clip("escape");
    bench.world.answers.lock().unwrap().push_back(DiscordError::MaybePosted("no answer".into()));
    let job = bench.failed(post(&["escape"], "gg"));
    let why = "Discord did not confirm the post. Look in #clips before you post it again.";
    assert_eq!((job.unsure, job.can_retry, job.error.as_deref()), (true, false, Some(why)));
    assert_eq!(job.webhook_id.as_deref(), Some("clips"), "the button for this channel goes on with it");
    assert!(bench.queue.retry(&job.id).is_err());
    let (title, body) = told_by_balloon(&job, false).unwrap();
    assert_eq!((title.as_str(), body), ("Not sure that it arrived", format!("{why}\nPost in #clips: The escape")));

    // It is a new post, and takes the copy that is there.
    bench.done(post(&["escape"], "gg"));
    bench.queue.dismiss(&job.id).unwrap();
    assert_eq!(bench.world.posts.lock().unwrap().len(), 1);
    assert_eq!(bench.world.copies_made.lock().unwrap().len(), 1);
}

#[test]
fn a_double_click_is_one_copy_and_after_a_change_the_new_one_takes_its_place() {
    let bench = Bench::new();
    let mut clip = bench.clip("escape");
    bench.world.is_slow.store(true, Ordering::Relaxed);
    let first = bench.ask(copy(&["escape"])).unwrap();
    assert_eq!(bench.ask(copy(&["escape"])).unwrap(), first);
    clip.edit = Some(json!(an_edit(&clip)));
    bench.catalogue().insert_clip(&clip).unwrap();
    let second = bench.ask(copy(&["escape"])).unwrap();
    assert_ne!(second, first);
    assert_eq!(bench.end(&first).state, JobState::Cancelled);
    bench.world.is_slow.store(false, Ordering::Relaxed);
    let done = bench.end(&second).result.unwrap();
    let made: Vec<(u64, u64)> =
        bench.world.copies_made.lock().unwrap().iter().map(|r| (r.start_ms, r.end_ms)).collect();
    assert_eq!(made, [(2_000, 9_000)]);
    assert_eq!(bench.world.clipboard.lock().unwrap()[0].to_string_lossy(), done.paths[0]);
    assert_eq!(names(&bench.exports_dir().join("For Discord")), [".copies.json", "The escape.mp4"]);
}

#[test]
fn the_copy_that_was_asked_for_last_lies_on_the_clipboard_in_the_end() {
    let bench = Bench::new();
    bench.clip("a");
    bench.clip("b");
    bench.world.is_slow.store(true, Ordering::Relaxed);
    let [_, _, last] = ["a", "b", "a"].map(|id| bench.ask(copy(&[id])).unwrap());
    bench.world.is_slow.store(false, Ordering::Relaxed);
    bench.end(&last);
    assert!(bench.world.clipboard.lock().unwrap()[0].ends_with("The a.mp4"));
    assert_eq!(bench.world.copies_made.lock().unwrap().len(), 2, "the finished one is taken");
}

#[test]
fn a_dead_address_is_told_before_anything_is_made() {
    let bench = Bench::new();
    bench.clip("escape");
    bench.world.channel_is_gone.store(true, Ordering::Relaxed);
    let job = bench.failed(post(&["escape"], ""));
    assert!(job.error.unwrap().contains("Remove it in Settings and add it again"));
    assert!(!job.can_retry);
    assert!(bench.world.copies_made.lock().unwrap().is_empty());
}

#[test]
fn taking_a_failed_post_off_the_list_removes_its_copy_unless_it_was_used() {
    let bench = Bench::new();
    bench.clip("escape");
    let folder = bench.exports_dir().join("For Discord");
    let fail = || {
        bench.world.answers.lock().unwrap().push_back(DiscordError::TooMany { wait_secs: 60 });
        bench.failed(post(&["escape"], "")).id
    };
    let id = fail();
    assert_eq!(names(&folder), [".copies.json", "The escape.mp4"]);
    bench.queue.dismiss(&id).unwrap();
    assert_eq!(names(&folder), [".copies.json"]);

    let id = fail();
    bench.done(copy(&["escape"]));
    bench.queue.dismiss(&id).unwrap();
    assert!(bench.world.clipboard.lock().unwrap()[0].is_file());
}

#[test]
fn what_cannot_work_is_refused_at_once() {
    let bench = Bench::new();
    let clip = bench.clip("escape");
    let refused = |request| bench.ask(request).unwrap_err();
    assert_eq!(refused(copy(&[])), "No clip is chosen.");
    assert_eq!(refused(copy(&["gone"])), "This clip is no longer in the Library.");
    assert_eq!(refused(copy(&["../escape"])), "Invalid clip_id");
    assert!(refused(post(&["escape"], &"x".repeat(2001))).contains("2000"));
    bench.world.config.lock().unwrap().upload.discord_webhooks.clear();
    assert_eq!(refused(post(&["escape"], "")), "This channel is no longer in Settings.");
    let mut old = an_edit(&clip);
    old.stamp = Some(EditStamp { file_size_bytes: 1, duration_ms: clip.duration_ms });
    let edit = Some(old);
    let old = JobRequest::CopyForDiscord { clip_ids: vec!["escape".into()], last_secs: None, edit, limit_mb: None };
    assert!(refused(old).contains("has been replaced"));
    assert!(bench.queue.all().is_empty());
}

#[test]
fn a_file_for_elsewhere_has_the_part_and_the_name_of_the_clip() {
    let bench = Bench::new();
    let Some(clip) = bench.film_to_encode("escape") else { return };
    let before = std::fs::read(&clip.file_path).unwrap();
    let edit = Some(an_edit(&clip));
    let save = |keep_hdr| JobRequest::SaveFile {
        clip_id: "escape".into(),
        edit: edit.clone(),
        output: OutputOptions::default(),
        keep_hdr,
    };
    let done = bench.done(save(true));
    assert_eq!((done.width, done.height, done.fps), (320, 180, 30));
    let file = PathBuf::from(&done.paths[0]);
    assert_eq!(file, bench.exports_dir().join("The escape.mp4"));
    assert_eq!(done.file_size_bytes, std::fs::metadata(&file).unwrap().len());
    let ffmpeg = resolve_ffmpeg_binary(None).unwrap();
    assert_eq!(count_audio_streams(&ffmpeg, &file), Some(1));
    // A second one does not take the place of the first.
    assert!(bench.done(save(true)).paths[0].ends_with("The escape (2).mp4"));
    assert_eq!(names(&bench.exports_dir()), ["The escape (2).mp4", "The escape.mp4"]);
    assert_eq!(std::fs::read(&clip.file_path).unwrap(), before);
    assert_eq!(names(&bench.clips_dir()), ["escape.mp4"]);
}

#[test]
fn a_new_clip_knows_where_it_came_from_and_has_its_tracks_apart() {
    let bench = Bench::new();
    let Some(mut clip) = bench.film_to_encode("escape") else { return };
    // Kept with the clip, and not sent along.
    let mut edit = an_edit(&clip);
    edit.tracks[1].muted = false;
    clip.edit = Some(json!(edit));
    bench.catalogue().insert_clip(&clip).unwrap();

    let request = JobRequest::SaveAsClip { clip_id: "escape".into(), edit: None, keep_hdr: true };
    let new = bench.done(request).clip.unwrap();
    assert_eq!(new.title, "The escape (Trim)");
    assert_eq!((new.origin, new.source_id.as_deref()), (ClipOrigin::Edit, Some("escape")));
    assert_eq!(new.recorded_at, clip.recorded_at);
    assert!(new.starred && new.created_at >= clip.created_at);
    assert!(near(new.duration_ms, 6_000), "{}", new.duration_ms);
    assert!(near(new.moment_ms.unwrap(), 2_000) && near(new.markers[0].timestamp_ms, 1_000));
    assert_eq!(new.file_size_bytes, std::fs::metadata(&new.file_path).unwrap().len());
    assert_eq!(new.file_path.parent(), Some(bench.clips_dir().as_path()));
    let ffmpeg = resolve_ffmpeg_binary(None).unwrap();
    assert_eq!((new.tracks.len(), count_audio_streams(&ffmpeg, &new.file_path)), (2, Some(2)));
    assert_eq!(*bench.world.pictures.lock().unwrap(), [new.id.clone()]);
    assert_eq!(bench.read(&new.id).file_path, new.file_path);
    assert_eq!(names(&bench.clips_dir()).len(), 2);
}

#[test]
fn the_edit_becomes_the_recording() {
    let bench = Bench::new();
    let Some(mut clip) = bench.film_to_encode("escape") else { return };
    let edit = an_edit(&clip);
    clip.edit = Some(json!(edit));
    bench.catalogue().insert_clip(&clip).unwrap();
    let request = JobRequest::ReplaceOriginal { clip_id: "escape".into(), edit, keep_hdr: true };
    let now = bench.done(request).clip.unwrap();

    assert!(near(now.duration_ms, 6_000), "{}", now.duration_ms);
    assert_eq!(now.file_size_bytes, std::fs::metadata(&clip.file_path).unwrap().len());
    assert_ne!(now.file_size_bytes, clip.file_size_bytes);
    assert!(now.starred && now.edit.is_none());
    assert!(near(now.moment_ms.unwrap(), 2_000) && near(now.markers[0].timestamp_ms, 1_000));
    let left: Vec<&str> = now.tracks.iter().map(|track| track.name.as_str()).collect();
    assert_eq!(left, ["Game"]);
    // What showed the old recording is gone, and a new picture is asked for.
    assert!(now.thumbnail_path.is_none() && names(&bench.paths.thumbnails_dir).is_empty());
    assert!(!bench.paths.previews_dir.join("escape").exists());
    assert_eq!(*bench.world.pictures.lock().unwrap(), ["escape"]);
    assert_eq!(names(&bench.clips_dir()), ["escape.mp4"]);
}

#[test]
fn what_a_file_still_holds_from_before_its_start_is_told_wherever_it_stays() {
    let bench = Bench::new();
    let Some(clip) = bench.film("escape") else { return };
    // Half a second after a picture that stands for itself, so it has to begin with that one.
    let edit = ClipEdit { start_ms: 2_500, options: EditOptions::default(), ..an_edit(&clip) };
    let (clip_id, kept) = ("escape".to_string(), Some(edit.clone()));
    let output = OutputOptions::default();
    for request in [
        JobRequest::SaveFile { clip_id: clip_id.clone(), edit: kept.clone(), output, keep_hdr: true },
        JobRequest::SaveAsClip { clip_id: clip_id.clone(), edit: kept, keep_hdr: true },
        JobRequest::ReplaceOriginal { clip_id, edit, keep_hdr: true },
    ] {
        let told = "The file still holds 0.5 seconds from before its start. Most players do not show them.";
        assert_eq!(bench.done(request).notes, [told]);
    }
}

#[test]
fn a_recording_that_the_catalogue_does_not_take_is_back_as_it_was() {
    let bench = Bench::new();
    let Some(clip) = bench.film("escape") else { return };
    let before = std::fs::read(&clip.file_path).unwrap();
    let db = bench.paths.db_file.clone();
    bench.world.meanwhile.lock().unwrap().replace(Box::new(move || {
        ClipCatalog::open(&db).unwrap().remove_entry("escape").unwrap();
    }));
    let edit = an_edit(&clip);
    let request = JobRequest::ReplaceOriginal { clip_id: "escape".into(), edit, keep_hdr: true };
    assert!(bench.failed(request).error.is_some());
    assert_eq!(names(&bench.clips_dir()), ["escape.mp4"]);
    assert!(std::fs::read(&clip.file_path).unwrap() == before);
}

#[test]
fn a_smaller_recording_keeps_the_edit_and_the_jobs_that_wait() {
    let bench = Bench::new();
    let mut clip = bench.clip("escape");
    clip.edit = Some(json!(an_edit(&clip)));
    bench.catalogue().insert_clip(&clip).unwrap();
    let smaller = bench.ask(shrink(&["escape"])).unwrap();
    let sent = JobRequest::CopyForDiscord {
        clip_ids: vec!["escape".into()],
        last_secs: None,
        edit: Some(an_edit(&clip)),
        limit_mb: None,
    };
    let waiting = bench.ask(sent).unwrap();

    let result = bench.end(&smaller).result.unwrap();
    let now = bench.read("escape");
    assert_eq!(now.file_size_bytes, clip.file_size_bytes / 2);
    assert_eq!(now.edit.as_ref().unwrap()["stamp"]["file_size_bytes"], now.file_size_bytes);
    assert_eq!(result.clip.unwrap().file_size_bytes, now.file_size_bytes);
    assert_eq!(result.notes, ["The clip takes 0.0 MB now, instead of 0.0 MB."]);
    assert!(now.starred && now.thumbnail_path.is_some());
    assert!(!bench.paths.previews_dir.join("escape").exists());

    assert_eq!(bench.end(&waiting).state, JobState::Done);
    // What is kept with the clip counts as well.
    bench.done(copy(&["escape"]));
    let made: Vec<(u64, u64)> =
        bench.world.copies_made.lock().unwrap().iter().map(|r| (r.start_ms, r.end_ms)).collect();
    assert_eq!(made, [(2_000, 9_000)], "the same part, so the same copy");
    assert_eq!(names(&bench.clips_dir()), ["escape.mp4"]);
}

#[test]
fn the_editor_lets_go_of_a_recording_that_is_replaced_and_goes_on_with_the_new_one() {
    let bench = Bench::new();
    let before = bench.clip("read-by-the-editor").file_size_bytes;
    let db = Arc::clone(&bench.db);
    let clip = move || Ok(db.lock().unwrap().get_clip("read-by-the-editor").unwrap().unwrap());
    // As FFmpeg has it open for minutes: nobody can move it meanwhile.
    let make = move |clip: &ClipRecord, stop: &AtomicBool| {
        let file = std::fs::OpenOptions::new().read(true).share_mode(1).open(&clip.file_path).unwrap();
        while clip.file_size_bytes == before && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(file.metadata().unwrap().len())
    };
    let making = std::thread::spawn(move || make_of(Slow::Sound, "read-by-the-editor", clip, make));
    let start = Instant::now();
    bench.done(shrink(&["read-by-the-editor"]));
    assert!(start.elapsed() < Duration::from_secs(4), "nobody had to wait for the editor");
    assert_eq!(making.join().unwrap(), Ok(before / 2));
}

#[test]
fn a_job_that_waits_does_not_cut_a_recording_that_was_replaced() {
    let bench = Bench::new();
    let Some(clip) = bench.film_to_encode("escape") else { return };
    let edit = an_edit(&clip);
    let request = JobRequest::ReplaceOriginal { clip_id: "escape".into(), edit, keep_hdr: true };
    let replacing = bench.ask(request).unwrap();
    let waiting = bench.ask(copy(&["escape"])).unwrap();
    let smaller = bench.ask(shrink(&["escape"])).unwrap();
    assert_eq!(bench.end(&replacing).state, JobState::Done);
    let job = bench.end(&waiting);
    assert_eq!((job.state, job.can_retry), (JobState::Failed, false));
    assert!(job.error.unwrap().contains("has been replaced"));
    assert!(bench.world.copies_made.lock().unwrap().is_empty());
    // To make it smaller no part is chosen.
    assert_eq!(bench.end(&smaller).state, JobState::Done);
}

#[test]
fn a_crash_with_the_catalogue_in_hand_does_not_lock_it() {
    let bench = Bench::new();
    let crash = || bench.desk.catalogue::<()>(|_| panic!("the test wants this"));
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(crash)).is_err());
    assert!(bench.db.lock().is_ok());
}

#[test]
fn several_clips_get_smaller_and_what_did_not_is_told() {
    let bench = Bench::new();
    for id in ["a", "b", "tiny", "gone"] {
        bench.clip(id);
    }
    std::fs::remove_file(bench.read("gone").file_path).unwrap();
    let done = bench.done(shrink(&["a", "b", "tiny", "gone"]));
    assert_eq!(
        done.notes,
        [
            "2 clips take 0.0 MB less room now.",
            "1 of 4 stayed as it was: It is small already.",
            "1 of 4 could not be made smaller: The video of \"The gone\" is not there any more.",
        ]
    );
    assert_eq!(names(&bench.clips_dir()), ["a.mp4", "b.mp4", "tiny.mp4"]);
    assert_eq!(std::fs::read_to_string(bench.read("tiny").file_path).unwrap(), "the recording of tiny");
}

#[test]
fn the_next_start_puts_right_what_was_left_in_the_middle() {
    let bench = Bench::new();
    let clip = bench.clip("escape");
    let parked = bench.clips_dir().join("escape.mp4.lumaclip-old");
    std::fs::rename(&clip.file_path, &parked).unwrap();
    std::fs::write(&clip.file_path, "a new one that the catalogue does not know").unwrap();
    let half = format!(".overwrite_{}.tmp.mp4", Uuid::new_v4().simple());
    std::fs::write(bench.clips_dir().join(half), "half").unwrap();
    bench.clip("other");
    bench.done(copy(&["escape", "other"]));
    let copies = bench.first_copy_is_old();

    clear_up(&bench.paths).unwrap();
    assert_eq!(names(&bench.clips_dir()), ["escape.mp4", "other.mp4"]);
    assert_eq!(std::fs::read_to_string(&clip.file_path).unwrap(), "the recording of escape");
    assert_eq!(names(&copies), [".copies.json", "The other.mp4"]);
}

#[test]
fn old_copies_go_from_an_earlier_clips_folder_too() {
    let bench = Bench::new();
    bench.clip("escape");
    bench.done(copy(&["escape"]));
    let copies = bench.first_copy_is_old();
    let paths = LumaClipPaths { default_clips_dir: bench.paths.data_dir.join("elsewhere"), ..bench.paths.clone() };
    AppConfig::default_with_clips_dir(paths.default_clips_dir.clone()).save(&paths.config_file).unwrap();

    clear_up(&paths).unwrap();
    assert_eq!(names(&copies), [".copies.json"]);
    assert_eq!(names(&bench.clips_dir()), ["escape.mp4"]);
}

#[test]
fn a_balloon_says_how_a_job_ended() {
    let job = |kind: &str, state, error: Option<&str>, result| JobInfo {
        id: String::new(),
        kind: kind.into(),
        clip_ids: Vec::new(),
        webhook_id: None,
        title: "Copy for Discord: Hades II, the last 30 s".into(),
        state,
        stage: String::new(),
        progress: None,
        result,
        error: error.map(str::to_string),
        can_retry: false,
        unsure: false,
        created_ms: 0,
    };
    let says = |job: &JobInfo, good_news| told_by_balloon(job, good_news).map(|(title, body)| format!("{title} | {body}"));
    let copied = |copied| Some(JobResult { copied, ..Default::default() });
    let copy = job("copy_for_discord", JobState::Done, None, copied(true));
    let copied_text = "Copied. Press Ctrl+V in Discord | Copy for Discord: Hades II, the last 30 s";
    assert_eq!(says(&copy, false).unwrap(), copied_text);
    let ready = |paths: &[&str], notes: &[&str]| JobResult {
        paths: paths.iter().map(|path| path.to_string()).collect(),
        notes: notes.iter().map(|note| note.to_string()).collect(),
        ..Default::default()
    };
    let not_there = |result| says(&job("copy_for_discord", JobState::Done, None, Some(result)), false).unwrap();
    assert_eq!(
        not_there(ready(&["a"], &["You copied something else meanwhile.", "It looks soft."])),
        "The copy is ready | You copied something else meanwhile. Open LumaClip to copy it. It looks soft.\n\
         Copy for Discord: Hades II, the last 30 s"
    );
    let several = not_there(ready(&["a", "b"], &["Another program is using the clipboard."]));
    let text = "The copies are ready | Another program is using the clipboard. Open LumaClip to copy them.\n";
    assert!(several.starts_with(text), "{several}");
    let failed = job("copy_for_discord", JobState::Failed, Some("Too long for 20 MB."), None);
    let why = "The copy was not made | Too long for 20 MB.\nCopy for Discord: Hades II, the last 30 s";
    assert_eq!(says(&failed, false).unwrap(), why);
    // Other good news only for those who want to hear when a clip is saved.
    let file = job("save_file", JobState::Done, None, copied(false));
    assert_eq!(says(&file, false), None);
    assert!(says(&file, true).unwrap().starts_with("The file is ready"));
    for quiet in [JobState::Waiting, JobState::Running, JobState::Cancelled] {
        assert_eq!(says(&job("save_file", quiet, None, None), true), None);
    }
    let stitch_ok = job("stitch_clips", JobState::Done, None, copied(false));
    assert!(says(&stitch_ok, true).unwrap().starts_with("The stitched clip is in the Library"));
    let stitch_err = job("stitch_clips", JobState::Failed, Some("Different formats."), None);
    assert!(says(&stitch_err, false).unwrap().starts_with("The clips were not stitched"));
}

fn stitch_req(
    clip_ids: &[&str],
    title: Option<&str>,
    allow_convert: bool,
    delete_originals: bool,
) -> JobRequest {
    JobRequest::StitchClips {
        clip_ids: clip_ids.iter().map(|id| id.to_string()).collect(),
        title: title.map(str::to_string),
        allow_convert,
        delete_originals,
    }
}

fn make_stitch_clip(
    bench: &Bench,
    id: &str,
    title: &str,
    secs: u64,
    recorded_at: &str,
    marker_ms: u64,
    hdr: Option<(u16, u16, u16)>,
) -> ClipRecord {
    let file_path = bench.clips_dir().join(format!("{id}.mp4"));
    std::fs::write(&file_path, format!("video {id}")).unwrap();
    let picture = bench.paths.thumbnails_dir.join(format!("{id}.webp"));
    std::fs::write(&picture, "picture").unwrap();
    std::fs::create_dir_all(bench.paths.previews_dir.join(id)).unwrap();
    let (is_hdr, hdr_stats, nit_timeline) = match hdr {
        Some((cll, fall, peak)) => (
            true,
            HdrLightStats { max_cll: cll, max_fall: fall },
            vec![PerSecondNitSample { sec_offset: 1, peak_nits: peak, avg_nits: fall }],
        ),
        None => (false, HdrLightStats::default(), Vec::new()),
    };
    let track = |index, name: &str| AudioTrackMeta {
        index,
        name: name.into(),
        sample_rate: 48_000,
        channels: 2,
    };
    let clip = ClipRecord {
        id: id.into(),
        title: title.into(),
        game_name: "Hades II".into(),
        game_exe: "Hades2.exe".into(),
        file_size_bytes: std::fs::metadata(&file_path).unwrap().len(),
        file_path,
        thumbnail_path: Some(picture),
        created_at: Utc::now(),
        recorded_at: Some(recorded_at.parse().unwrap()),
        duration_ms: secs * 1000,
        width: 320,
        height: 180,
        fps: 30,
        codec: ClipCodec::Av110Bit,
        is_hdr,
        hdr_stats,
        starred: false,
        tracks: vec![track(0, "Game"), track(1, "Voice chat")],
        markers: vec![HighlightMarker {
            id: format!("pin-{id}"),
            timestamp_ms: marker_ms,
            kind: MarkerKind::ManualPin,
            label: Some(format!("Pin {id}")),
        }],
        nit_timeline,
        moment_ms: None,
        ..Default::default()
    };
    bench.catalogue().insert_clip(&clip).unwrap();
    bench.read(id)
}

#[test]
fn a_stitch_job_keeps_originals_offsets_markers_and_sorts_by_newest() {
    let bench = Bench::new();
    let c1 = make_stitch_clip(
        &bench,
        "first",
        "Hades II — Dec 25 19:07",
        10,
        "2026-12-25T19:07:00Z",
        2_000,
        Some((700, 150, 600)),
    );
    // Deliberately make the middle clip the newest recorded_at to verify max selection.
    let c2 = make_stitch_clip(
        &bench,
        "second",
        "Final boss",
        15,
        "2026-12-25T19:10:00Z",
        4_000,
        Some((1_000, 220, 950)),
    );
    let c3 = make_stitch_clip(
        &bench,
        "third",
        "Hades II — Dec 25 19:09",
        7,
        "2026-12-25T19:09:00Z",
        1_500,
        Some((850, 180, 800)),
    );
    *bench.world.stitch_durations_ms.lock().unwrap() = Some(vec![10_000, 15_000, 7_000]);

    let done = bench.done(stitch_req(&["first", "second", "third"], None, false, false));
    let new = done.clip.expect("stitched clip record");

    assert_eq!(new.title, "Hades II (3 clips)");
    assert_eq!(new.game_name, "Hades II");
    assert_eq!(new.game_exe, "Hades2.exe");
    assert_eq!(new.origin, ClipOrigin::Edit);
    assert_eq!(new.recorded_at, c2.recorded_at);
    assert_eq!(new.duration_ms, 32_000);
    assert_eq!(new.file_size_bytes, std::fs::metadata(&new.file_path).unwrap().len());
    assert!(new.file_path.file_name().unwrap().to_string_lossy().contains("_stitch_"));
    assert_eq!(new.hdr_stats, HdrLightStats { max_cll: 1_000, max_fall: 220 });
    assert_eq!(new.moment_ms, None);
    assert_eq!(new.moment(), 26_500);
    assert_eq!(done.deleted_originals, None);
    assert_eq!(done.failed_original_deletes, None);
    assert!(done.notes.is_empty());

    let nits: Vec<u32> = new.nit_timeline.iter().map(|s| s.sec_offset).collect();
    assert_eq!(nits, [1, 11, 26]);

    let pins: Vec<(u64, &str)> = new
        .markers
        .iter()
        .filter(|m| m.kind == MarkerKind::ManualPin)
        .map(|m| (m.timestamp_ms, m.label.as_deref().unwrap()))
        .collect();
    assert_eq!(
        pins,
        [(2_000, "Pin first"), (14_000, "Pin second"), (26_500, "Pin third")]
    );
    let joins: Vec<(u64, &str)> = new
        .markers
        .iter()
        .filter(|m| m.kind == MarkerKind::StitchJoin)
        .map(|m| (m.timestamp_ms, m.label.as_deref().unwrap()))
        .collect();
    assert_eq!(joins, [(10_000, "Clip 2 — Final boss"), (25_000, "Clip 3")]);

    assert_eq!(*bench.world.pictures.lock().unwrap(), [new.id.clone()]);
    assert!(bench.world.removed_originals.lock().unwrap().is_empty());
    for src in [c1, c2, c3] {
        assert!(src.file_path.exists());
        assert!(bench.catalogue().get_clip(&src.id).unwrap().is_some());
    }
    assert!(bench.catalogue().unread_receipt().unwrap().is_none());
}

#[test]
fn stitch_delete_originals_runs_strictly_post_commit_without_receipt() {
    let bench = Bench::new();
    let c1 = make_stitch_clip(&bench, "a", "One", 10, "2026-12-25T19:00:00Z", 1_000, None);
    let c2 = make_stitch_clip(&bench, "b", "Two", 10, "2026-12-25T19:01:00Z", 1_000, None);

    let world = Arc::clone(&bench.world);
    let db_file = bench.paths.db_file.clone();
    let (p1, p2) = (c1.file_path.clone(), c2.file_path.clone());
    bench.world.meanwhile.lock().unwrap().replace(Box::new(move || {
        // Before commit, nothing may have been deleted yet even with delete_originals = true.
        assert!(world.removed_originals.lock().unwrap().is_empty());
        assert!(p1.exists() && p2.exists());
        let cat = ClipCatalog::open(&db_file).unwrap();
        assert!(cat.get_clip("a").unwrap().is_some());
        assert!(cat.get_clip("b").unwrap().is_some());
    }));

    let done = bench.done(stitch_req(&["a", "b"], Some("Combined"), false, true));
    let new = done.clip.expect("stitched clip committed");
    assert_eq!(new.title, "Combined");
    assert_eq!(done.deleted_originals, Some(2));
    assert_eq!(done.failed_original_deletes, Some(0));
    assert_eq!(done.notes, ["2 originals moved to Recycle Bin."]);
    assert_eq!(
        *bench.world.removed_originals.lock().unwrap(),
        [c1.file_path.clone(), c2.file_path.clone()]
    );
    assert!(new.file_path.exists());
    assert!(!c1.file_path.exists() && !c2.file_path.exists());
    assert!(!bench.paths.previews_dir.join("a").exists());
    assert!(!bench.paths.previews_dir.join("b").exists());
    assert!(bench.catalogue().get_clip("a").unwrap().is_none());
    assert!(bench.catalogue().get_clip("b").unwrap().is_none());
    assert!(bench.catalogue().get_clip(&new.id).unwrap().is_some());
    assert!(bench.catalogue().unread_receipt().unwrap().is_none());
    assert_eq!(bench.world.library_changes.load(Ordering::Relaxed), 1);
}

#[test]
fn stitch_failure_or_cancel_never_deletes_originals_and_cleans_temp() {
    let bench = Bench::new();
    let c1 = make_stitch_clip(&bench, "a", "One", 10, "2026-12-25T19:00:00Z", 1_000, None);
    let c2 = make_stitch_clip(&bench, "b", "Two", 10, "2026-12-25T19:01:00Z", 1_000, None);

    // Format mismatch refusal cannot be retried and never deletes originals.
    bench.world.stitch_error.lock().unwrap().replace(
        "These clips have different video formats and cannot be stitched losslessly. Remove the flagged clip(s) or turn on \"Convert all clips to match\"."
            .into(),
    );
    let failed = bench.failed(stitch_req(&["a", "b"], None, false, true));
    assert!(!failed.can_retry);
    assert!(failed.error.unwrap().contains("different video formats"));
    assert!(bench.world.removed_originals.lock().unwrap().is_empty());
    assert!(c1.file_path.exists() && c2.file_path.exists());
    assert_eq!(names(&bench.clips_dir()), ["a.mp4", "b.mp4"]);

    // Cancellation mid-stitch never deletes originals and leaves no temp files behind.
    bench.world.is_slow.store(true, Ordering::Relaxed);
    let id = bench.ask(stitch_req(&["a", "b"], None, false, true)).unwrap();
    while bench.told.recv_timeout(Duration::from_secs(10)).unwrap().stage != "Stitching clips" {}
    std::thread::sleep(Duration::from_millis(100));
    bench.queue.cancel(&id).unwrap();
    assert_eq!(bench.end(&id).state, JobState::Cancelled);
    assert!(bench.world.removed_originals.lock().unwrap().is_empty());
    assert!(c1.file_path.exists() && c2.file_path.exists());
    assert!(bench.catalogue().get_clip("a").unwrap().is_some());
    assert!(bench.catalogue().get_clip("b").unwrap().is_some());
    assert_eq!(names(&bench.clips_dir()), ["a.mp4", "b.mp4"]);
}

#[test]
fn stitch_partial_recycle_failure_keeps_committed_clip_and_reports_warning() {
    let bench = Bench::new();
    let c1 = make_stitch_clip(&bench, "a", "One", 10, "2026-12-25T19:00:00Z", 1_000, None);
    let c2 = make_stitch_clip(&bench, "b", "Two", 10, "2026-12-25T19:01:00Z", 1_000, None);
    let c3 = make_stitch_clip(&bench, "c", "Three", 10, "2026-12-25T19:02:00Z", 1_000, None);

    *bench.world.remove_results.lock().unwrap() = VecDeque::from([
        Ok(true),
        Err(anyhow::anyhow!("another program has the file open")),
        Ok(true),
    ]);

    let done = bench.done(stitch_req(&["a", "b", "c"], None, false, true));
    let new = done.clip.expect("stitched clip remains committed");
    assert_eq!(done.deleted_originals, Some(2));
    assert_eq!(done.failed_original_deletes, Some(1));
    assert_eq!(
        done.notes,
        [
            "2 originals moved to Recycle Bin.",
            "1 of 3 original clips could not be deleted: another program has the file open",
        ]
    );
    assert!(new.file_path.exists());
    assert!(bench.catalogue().get_clip(&new.id).unwrap().is_some());
    assert!(!c1.file_path.exists() && bench.catalogue().get_clip("a").unwrap().is_none());
    assert!(c2.file_path.exists() && bench.catalogue().get_clip("b").unwrap().is_some());
    assert!(!c3.file_path.exists() && bench.catalogue().get_clip("c").unwrap().is_none());
    assert!(bench.catalogue().unread_receipt().unwrap().is_none());
}

#[test]
fn stitch_rejects_fewer_than_two_distinct_or_non_video_clips() {
    let bench = Bench::new();
    make_stitch_clip(&bench, "a", "One", 10, "2026-12-25T19:00:00Z", 1_000, None);
    assert_eq!(
        bench.ask(stitch_req(&["a"], None, false, false)).unwrap_err(),
        "Select at least 2 clips to stitch together."
    );
    assert_eq!(
        bench.ask(stitch_req(&["a", "a"], None, false, false)).unwrap_err(),
        "Select at least 2 clips to stitch together."
    );
    assert_eq!(
        bench.ask(stitch_req(&["a", "missing"], None, false, false)).unwrap_err(),
        "This clip is no longer in the Library."
    );

    let bad_path = bench.clips_dir().join("not_video.png");
    std::fs::write(&bad_path, "png bytes").unwrap();
    bench
        .catalogue()
        .insert_clip(&ClipRecord {
            id: "bad-video".into(),
            title: "Not a video".into(),
            file_path: bad_path,
            file_size_bytes: 9,
            duration_ms: 1_000,
            width: 0,
            height: 0,
            ..Default::default()
        })
        .unwrap();
    let failed = bench.failed(stitch_req(&["a", "bad-video"], None, false, true));
    assert!(!failed.can_retry);
    assert!(failed.error.unwrap().contains("not a valid video clip"));
    assert!(bench.world.stitch_requests.lock().unwrap().is_empty());
    assert!(bench.world.removed_originals.lock().unwrap().is_empty());
}
