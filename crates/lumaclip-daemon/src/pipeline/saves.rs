//! Turns footage into a clip in the Library: replays, manual recordings, and what follows a save.

use super::*;
use crate::recycle::remover_by_the_rule;
use crate::thumbnails::picture_time;
use lumaclip_buffer::{ClipGap, MuxResult, SpillPart};
use lumaclip_core::{automatic_title, ClipOrigin, TidyRules};
use lumaclip_export::generate_tonemapped_thumbnail;

pub(super) fn reap_finished_workers(workers: &mut Vec<JoinHandle<()>>) {
    let mut i = 0;
    while i < workers.len() {
        if workers[i].is_finished() {
            let h = workers.swap_remove(i);
            let _ = h.join();
        } else {
            i += 1;
        }
    }
}

/// Starts what a save works with besides the footage, for a recorder that has just been
/// started, and gives the notifier that carries it to every save.
pub(super) fn start_save_services(
    ui_tx: Option<UiSender<DaemonUiEvent>>,
    paths: &LumaClipPaths,
    cfg: &Arc<RwLock<AppConfig>>,
    telemetry: &Arc<RwLock<DaemonTelemetry>>,
) -> UiNotifier {
    // A film that was made to show that recording works is of no use any more.
    let _ = std::fs::remove_dir_all(paths.proof_dir());
    let telemetry = Arc::clone(telemetry);
    let playing = move || {
        let tel = telemetry.read();
        let is_game = |exe: &str| exe != "explorer.exe";
        tel.state != RecorderState::Off && tel.active_game_exe.as_deref().is_some_and(is_game)
    };
    let picture_cfg = Arc::clone(cfg);
    let make_picture = move |clip: &ClipRecord, picture: &Path| {
        let ffmpeg = picture_cfg.read().ffmpeg_path.clone();
        let max_cll = clip.hdr_stats.max_cll;
        let at_ms = picture_time(clip);
        generate_tonemapped_thumbnail(&clip.file_path, picture, at_ms, clip.is_hdr, max_cll, ffmpeg.as_deref())
    };
    let picture_tx = Mutex::new(ui_tx.clone());
    let on_ready = move |clip_id, picture: PathBuf| {
        if let Some(tx) = &*picture_tx.lock() {
            let thumbnail_path = picture.to_string_lossy().into_owned();
            let _ = tx.send(DaemonUiEvent::ThumbnailReady { clip_id, thumbnail_path });
        }
    };
    let mut ui = UiNotifier::new(ui_tx);
    ui.thumbnails =
        ThumbnailQueue::start(paths.clone(), playing.clone(), make_picture, Box::new(on_ready));
    ui.waiting = WaitingRecordings::start(Arc::clone(cfg), paths.clone(), ui.clone(), playing);
    ui
}

/// A clip that is in the library now.
#[derive(Debug, Clone)]
pub(super) struct SavedClip {
    pub(super) id: String,
    pub(super) path: PathBuf,
    pub(super) title: String,
    pub(super) duration_ms: u64,
    /// When its last picture was recorded.
    pub(super) ended_at: DateTime<Utc>,
    /// The breaks in the recording that it jumps over.
    pub(super) gaps: Vec<ClipGap>,
    pub(super) unreadable_ms: u64,
}

impl SavedClip {
    /// When its first picture was recorded.
    pub(super) fn began_at(&self) -> DateTime<Utc> {
        let breaks: u64 = self.gaps.iter().map(|gap| gap.length_ms).sum();
        earlier(self.ended_at, self.duration_ms.saturating_add(breaks))
    }

    /// From when to when nothing was recorded, for each jump in the clip.
    pub(super) fn breaks(&self) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
        let mut later_breaks = 0u64;
        let of = |gap: &ClipGap| {
            let footage_after = self.duration_ms.saturating_sub(gap.at_ms);
            let to = earlier(self.ended_at, footage_after.saturating_add(later_breaks));
            later_breaks = later_breaks.saturating_add(gap.length_ms);
            (earlier(to, gap.length_ms), to)
        };
        self.gaps.iter().rev().map(of).collect()
    }

    /// `trial`: see [`Footage::trial`].
    pub(super) fn announcement(&self, game_name: &str, notes: Vec<String>, trial: bool) -> DaemonUiEvent {
        DaemonUiEvent::ReplaySaved {
            clip_id: self.id.clone(),
            file_path: self.path.to_string_lossy().into_owned(),
            game_name: game_name.into(),
            duration_ms: self.duration_ms,
            notes,
            trial,
        }
    }
}

fn earlier(at: DateTime<Utc>, ms: u64) -> DateTime<Utc> {
    let ms = i64::try_from(ms).ok().and_then(chrono::Duration::try_milliseconds);
    ms.and_then(|ms| at.checked_sub_signed(ms)).unwrap_or(at)
}

/// How long a save waits for the newest footage, which is still on its way to the drive when
/// the key is pressed. After that it saves what is there.
const WAIT_FOR_NEWEST: Duration = Duration::from_millis(1_500);

/// Saves the footage that was ordered for a replay of `asked_secs` seconds. How that went is
/// told with an event (`notify_event`) or to whoever waits for the `reply`. When it became
/// more than one clip, they are told as one: the longest, with a note on the others.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_replay_save_job(
    order: ReplayOrder,
    asked_secs: u32,
    footage: Footage,
    cfg: AppConfig,
    paths: LumaClipPaths,
    notify_event: bool,
    ui_notifier: UiNotifier,
    reply: Option<Sender<Result<(String, PathBuf)>>>,
    ticket: SaveTicket,
) -> Option<JoinHandle<()>> {
    let reply_on_spawn_err = reply.clone();
    let ui_on_spawn_err = ui_notifier.clone();
    match thread::Builder::new()
        .name("lumaclip-save-muxer".into())
        .spawn(move || {
            // Counted from when the save was accepted, so that flushing the GOP in progress
            // and getting this thread going are part of it.
            let requested = ticket.accepted;
            let mut waited = Duration::ZERO;
            // A crash in here has to end like any failed save: said out loud, with the
            // "saving" sign taken down (the ticket does that when it goes).
            let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let replay = order.wait(WAIT_FOR_NEWEST);
                waited = requested.elapsed();
                let (clips, error) = save_replay(&replay, &footage, &cfg, &paths, &ui_notifier)?;
                let notes = notes::on_a_replay(&clips, asked_secs, &footage, &replay.notes);
                let clip = clips.iter().max_by_key(|clip| clip.duration_ms).cloned();
                Ok((clip.context(NothingRecorded)?, clips, notes, error))
            }));
            let (clip, clips, notes, error) = match attempt.unwrap_or_else(|payload| Err(crashed(payload))) {
                Ok(saved) => saved,
                Err(e) => {
                    drop(ticket);
                    tracing::error!("No replay was saved: {e:#}");
                    let message = about_a_failed("clip", &e, &cfg);
                    if let Some(tx) = reply {
                        let _ = tx.send(Err(anyhow!(message.clone())));
                    }
                    if notify_event {
                        ui_notifier.notify(if e.is::<NothingRecorded>() {
                            DaemonUiEvent::NothingToSave { message }
                        } else {
                            DaemonUiEvent::PipelineError { message }
                        });
                    }
                    return;
                }
            };
            // The times before the arrow: the diagnostics export cuts such a line off at the
            // path (a clip's file name is a window title).
            for clip in &clips {
                tracing::info!(
                    "Saved replay {} ({asked_secs} s asked for) in {} ms ({} ms of it until the newest frames were in the buffer) -> {}",
                    clip.id,
                    requested.elapsed().as_millis(),
                    waited.as_millis(),
                    clip.path.display()
                );
            }
            // The "saving" sign comes down first, naming the clip that takes its place; then
            // the clip is announced.
            ticket.saved(&clip.id);
            // The answer to a button says only that it has worked, not what there is to know
            // about the clip.
            if notify_event || !notes.is_empty() {
                ui_notifier.notify(clip.announcement(&footage.game_name, notes, footage.trial));
            }
            if let Some(tx) = reply {
                let _ = tx.send(Ok((clip.id.clone(), clip.path.clone())));
            }
            if let Some(e) = error {
                tracing::error!("What was recorded before the picture changed is not saved: {e:#}");
                let message = about_a_failed("part before the picture changed", &e, &cfg);
                ui_notifier.notify(DaemonUiEvent::PipelineError { message });
            }
            // What was in the way of an earlier recording may be gone.
            ui_notifier.waiting.look();
            // Last, with everyone told: this looks at every clip's file, and nobody should
            // have to wait for that to learn that their clip is saved.
            if !footage.trial {
                make_room_after_save(&cfg, &paths, &clips, &ui_notifier, &mut remover_by_the_rule());
            }
        }) {
        Ok(h) => Some(h),
        Err(e) => {
            // The ticket went with the thread that never ran, so the "saving" sign is down
            // already. What is still owed is the reason.
            tracing::error!("Could not start the save thread: {e}");
            let e = anyhow!("the save could not be started ({e})");
            if let Some(tx) = reply_on_spawn_err {
                let _ = tx.send(Err(e));
            } else if notify_event {
                ui_on_spawn_err.notify(DaemonUiEvent::PipelineError {
                    message: format!("The clip was not saved: {e}"),
                });
            }
            None
        }
    }
}

/// Marks the error of a replay for which there is no footage at all.
#[derive(Debug, Clone, Copy)]
pub(super) struct NothingRecorded;

impl std::fmt::Display for NothingRecorded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The recording has only just started. Try again in a few seconds.")
    }
}

/// Marks the error of a replay or a picture whose file is finished and only misses its entry
/// in the library. The file stays: nobody can record that moment again. Holds the sentence
/// that says where it is.
#[derive(Debug)]
pub(crate) struct NotListed(pub(crate) String);

impl std::fmt::Display for NotListed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why there is no new `what` ("clip" or "picture") in the library, for the user.
pub(super) fn about_a_failed(what: &str, e: &anyhow::Error, cfg: &AppConfig) -> String {
    if e.is::<NothingRecorded>() {
        return e.to_string();
    }
    if e.is::<NotListed>() {
        return format!("{e} ({})", e.root_cause());
    }
    format!("The {what} was not saved: {}", why_not_saved(e, cfg))
}

/// Why a save failed, for the user. A full drive is not reported the way Windows does.
pub(super) fn why_not_saved(e: &anyhow::Error, cfg: &AppConfig) -> String {
    let mut causes = e.chain().filter_map(|cause| cause.downcast_ref::<std::io::Error>());
    if causes.any(|io| io.kind() == std::io::ErrorKind::StorageFull) {
        let drive = ClipCatalog::drive_name(&clips_drive(cfg).0);
        return format!("{drive} is full. {MAKE_ROOM}");
    }
    if e.is::<SpillReadFailure>() {
        return format!("its file could not be read ({})", e.root_cause());
    }
    format!("{e:#}")
}

const MAKE_ROOM: &str = "Make room there, or choose another clips folder in Settings";

/// Saves a manual recording that has ended.
pub(super) fn spawn_manual_save_job(
    recording: SpillWriter,
    footage: Footage,
    cfg: AppConfig,
    paths: LumaClipPaths,
    ui_notifier: UiNotifier,
) -> Option<JoinHandle<()>> {
    // Said here, on the thread that stopped the recording: its save is on the way.
    let ticket = ui_notifier.begin_save(SaveKind::Recording, &footage.game_name);
    let ui_on_spawn_err = ui_notifier.clone();
    let outcome = Arc::clone(&footage.outcome);
    let spawned = thread::Builder::new().name("lumaclip-save-muxer".into()).spawn(move || {
        let outcome = save_ended_recording(recording, &footage, &cfg, &paths, &ui_notifier, ticket);
        let _ = footage.outcome.set(outcome);
    });
    match spawned {
        Ok(h) => Some(h),
        Err(e) => {
            let _ = outcome.set(Outcome::NotYet);
            // The ticket went with the thread that never ran. The recording is still in its
            // file, and whatever was not written yet is on its way there.
            tracing::error!("Could not start saving the manual recording: {e}");
            ui_on_spawn_err.notify(DaemonUiEvent::PipelineError {
                message: format!(
                    "The recording is not saved yet: the save could not be started ({e}). {KEPT}"
                ),
            });
            ui_on_spawn_err.waiting.look();
            None
        }
    }
}

fn save_ended_recording(
    recording: SpillWriter,
    footage: &Footage,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui: &UiNotifier,
    ticket: SaveTicket,
) -> Outcome {
    let spill_path = recording.path().to_path_buf();
    let nothing_recorded = |why: String| {
        ui.notify(DaemonUiEvent::PipelineError {
            message: format!("Nothing was recorded: {why}"),
        });
        Outcome::Nothing
    };
    let FinishedSpill { file, failure } = match recording.finish() {
        Ok(finished) => finished,
        Err(e) => {
            drop(ticket);
            tracing::error!("The recording {} did not end well: {e:#}", spill_path.display());
            if !spill_path.exists() {
                remove_notes(&spill_path);
                return nothing_recorded(e.to_string());
            }
            // What did reach the file is saved like any recording that waits.
            ui.notify(DaemonUiEvent::PipelineError {
                message: format!("{e} LumaClip saves what there is of it."),
            });
            ui.waiting.look();
            return Outcome::NotYet;
        }
    };
    let parts = file.parts().to_vec();
    // Before the file is let go: from then on it looks like one that waits to be saved.
    let claim = SpillSaveClaim::claim_own(&spill_path);
    drop(file);
    if parts.is_empty() {
        drop(ticket);
        remove_spill_and_notes(&spill_path);
        if let Some(why) = failure {
            return nothing_recorded(why);
        }
        ui.notify(DaemonUiEvent::NothingToSave {
            message: format!("Nothing was recorded: {}.", notes::why_empty(footage)),
        });
        return Outcome::Nothing;
    }

    let about = AboutFootage::now(&footage.game_name, &footage.game_exe);
    about.write_beside(&spill_path);
    let is_over = || ui.closing.has_lasted(CLOSING_WAITS);
    let RecordingSave { clips, error } =
        save_recording(&spill_path, &parts, &about, about.wall, cfg, paths, ui, &is_over);
    if error.is_none() {
        // Only now is all of the footage in clips: the file it was in can go.
        remove_spill_and_notes(&spill_path);
    }
    match clips.first() {
        Some(first) => {
            tracing::info!("Saved manual recording {} -> {}", first.id, first.path.display());
            ticket.saved(&first.id);
            let notes = notes::on_a_recording(&clips, footage, failure.as_deref());
            ui.notify(first.announcement(&footage.game_name, notes, footage.trial));
        }
        None => drop(ticket),
    }
    let outcome = if error.is_none() { Outcome::Saved } else { Outcome::NotYet };
    if let Some(e) = error {
        if e.is::<LumaClipCloses>() {
            tracing::info!("The recording {} is saved at the next start", spill_path.display());
            return outcome;
        }
        // The file is the only copy of the footage. It stays until a later try has saved it.
        tracing::error!(
            "Failed to save manual recording: {e:#} (footage kept at {})",
            spill_path.display()
        );
        ui.notify(DaemonUiEvent::PipelineError {
            message: about_a_failed_recording(&clips, &e, cfg),
        });
        note_failed_try(&spill_path, &e, cfg);
    }
    drop(claim);
    ui.waiting.look();
    if !clips.is_empty() && !footage.trial {
        make_room_after_save(cfg, paths, &clips, ui, &mut remover_by_the_rule());
    }
    outcome
}

/// So long after LumaClip was told to close, a recording that has just ended may still become
/// a clip. A longer one stays in its file, and the next start saves it.
pub(super) const CLOSING_WAITS: Duration = Duration::from_secs(10);

const KEPT: &str = "The footage was kept, and LumaClip tries again by itself.";

/// `clips`: what was saved of it before it failed.
fn about_a_failed_recording(clips: &[SavedClip], e: &anyhow::Error, cfg: &AppConfig) -> String {
    let why = why_not_saved(e, cfg);
    if clips.is_empty() {
        return format!("The recording is not saved yet: {why}. {KEPT}");
    }
    format!("Part of the recording is saved: {}. The rest is not saved yet: {why}. {KEPT}", named(clips))
}

/// "Hades II — Dec 24 21:14" (10:00)
pub(super) fn named(clips: &[SavedClip]) -> String {
    let name = |clip: &SavedClip| {
        let length = crate::health::clock(((clip.duration_ms + 500) / 1000) as u32);
        format!("\"{}\" ({length})", clip.title)
    };
    clips.iter().map(name).collect::<Vec<_>>().join(", ")
}

pub(super) fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no details".into())
}

pub(crate) fn sanitize_clip_stem(game_name: &str) -> String {
    let mut collapsed = String::new();
    let mut prev_sep = false;
    for ch in game_name.trim().chars() {
        let mapped = if ch.is_alphanumeric() || ch == '-' {
            prev_sep = false;
            ch
        } else {
            if prev_sep {
                continue;
            }
            prev_sep = true;
            '_'
        };
        collapsed.push(mapped);
    }
    let trimmed = collapsed.trim_matches(|c| c == '_' || c == '-');
    let capped = if trimmed.chars().count() > 40 {
        trimmed
            .chars()
            .take(40)
            .collect::<String>()
            .trim_end_matches(|c| c == '_' || c == '-')
            .to_string()
    } else {
        trimmed.to_string()
    };
    if capped.is_empty() {
        "Desktop".to_string()
    } else {
        capped
    }
}

/// Makes the folder that `what` ("clips", "screenshots") are about to be written to. When
/// that fails because the drive is not connected (a memory card that was taken out, an
/// external drive that is switched off), the error says so and what to do, instead of the
/// bare Windows error ("The system cannot find the path specified").
pub(crate) fn ensure_output_folder(dir: &Path, what: &str) -> Result<()> {
    let Err(e) = std::fs::create_dir_all(dir) else {
        return Ok(());
    };
    Err(match ClipCatalog::offline_drive(dir) {
        Some(drive) => anyhow!(
            "{drive} is not connected, and that is where your {what} are saved. Reconnect it, or choose another clips folder in Settings"
        ),
        None => anyhow!(e).context(format!(
            "could not create the {what} folder '{}'",
            dir.display()
        )),
    })
}

/// Where the clip `clip_id` is going to be. Its folder is there when this returns.
pub(super) fn clip_destination(
    clip_id: &str,
    game_name: &str,
    at: DateTime<Utc>,
    cfg: &AppConfig,
) -> Result<PathBuf> {
    let layout = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir);
    ensure_output_folder(&layout.clips_dir, "clips")?;
    let stem = sanitize_clip_stem(game_name);
    let short_id = &clip_id[..8.min(clip_id.len())];
    let at = at.with_timezone(&chrono::Local).format("%Y-%m-%d_%H-%M-%S_%3f");
    Ok(layout.clips_dir.join(format!("{stem}_{at}_{short_id}.mp4")))
}

/// Said before anything is written when the clips drive has no room for a file of this size,
/// instead of after it has been filled up.
pub(super) fn check_room(needed: u64, cfg: &AppConfig) -> Result<()> {
    let (folder, free) = clips_drive(cfg);
    match free {
        Some(free) if free < needed => Err(anyhow!(
            "{} has {} free, and this needs {}. {MAKE_ROOM}",
            ClipCatalog::drive_name(&folder),
            size_in_words(free),
            size_in_words(needed)
        )),
        _ => Ok(()),
    }
}

/// The clips folder, and how much is free there. The folder is made by the first save; until
/// then its drive is asked.
pub(super) fn clips_drive(cfg: &AppConfig) -> (PathBuf, Option<u64>) {
    let folder = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir;
    let there = folder.ancestors().find(|dir| dir.exists());
    let free = there.and_then(free_space_bytes);
    (folder, free)
}

fn size_in_words(bytes: u64) -> String {
    const GB: u64 = 1 << 30;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else {
        format!("{} MB", bytes >> 20)
    }
}

/// A clip that is about to be made: where its file goes, and what the file does not say.
struct NewClip<'a> {
    id: String,
    path: PathBuf,
    origin: ClipOrigin,
    about: &'a AboutFootage,
    /// The time in its title and its file name.
    named_after: DateTime<Utc>,
}

impl<'a> NewClip<'a> {
    fn new(
        origin: ClipOrigin,
        about: &'a AboutFootage,
        named_after: DateTime<Utc>,
        cfg: &AppConfig,
    ) -> Result<Self> {
        let id = Uuid::new_v4().to_string();
        let path = clip_destination(&id, &about.game_name, named_after, cfg)?;
        Ok(Self { id, path, origin, about, named_after })
    }

    /// Puts the clip in the library now that its file is there, and asks for its picture.
    fn enter(self, mux: MuxResult, paths: &LumaClipPaths, ui: &UiNotifier) -> Result<SavedClip> {
        let started = Instant::now();
        let ended_at = self.about.time_of(mux.end_pts_us);
        let first_mark = mux.markers.iter().filter(|m| m.kind == MarkerKind::ManualPin).map(|m| m.timestamp_ms).min();
        let record = ClipRecord {
            id: self.id,
            title: automatic_title(&self.about.game_name, self.named_after),
            game_name: self.about.game_name.clone(),
            game_exe: self.about.game_exe.clone(),
            file_path: self.path,
            created_at: Utc::now(),
            recorded_at: Some(ended_at),
            origin: self.origin,
            // A long recording is about the first thing its player marked. For a replay the
            // library works it out from the end, where the key was pressed.
            moment_ms: first_mark.filter(|_| self.origin == ClipOrigin::Recording),
            duration_ms: mux.duration_ms,
            width: mux.width,
            height: mux.height,
            fps: mux.fps,
            codec: mux.codec.into(),
            is_hdr: mux.is_hdr,
            sdr_white_nits: mux.sdr_white_nits,
            hdr_stats: mux.hdr_stats,
            mastering_display: mux.mastering_display,
            file_size_bytes: mux.file_size_bytes,
            tracks: mux.tracks,
            markers: mux.markers,
            nit_timeline: mux.nit_timeline,
            ..Default::default()
        };
        // Everybody waits for the library while it is written to, so not at the pace of a
        // thread that lets everything else go first.
        without_delay(|| {
            add_clip_to_library(&paths.db_file, &record.id, |catalog| catalog.insert_new_clip(&record))
        })?;
        // Where the time went: reading the footage back, writing the file, the drive confirming
        // it, the file getting its name (slow only when a scanner holds the new file), the
        // library. On a slow drive writing and confirming are nearly all of it.
        tracing::info!(
            "Clip {}: {:.0} MB, {:.1} s of footage; read {} ms, written {} ms, drive flush {} ms, named {} ms, library {} ms",
            record.id,
            record.file_size_bytes as f64 / 1_000_000.0,
            record.duration_ms as f64 / 1000.0,
            mux.timings.read.as_millis(),
            mux.timings.write.as_millis(),
            mux.timings.flush.as_millis(),
            mux.timings.rename.as_millis(),
            started.elapsed().as_millis()
        );
        ui.thumbnails.request(&record.id);
        Ok(SavedClip {
            id: record.id,
            path: record.file_path,
            title: record.title,
            duration_ms: record.duration_ms,
            ended_at,
            gaps: mux.gaps,
            unreadable_ms: mux.unreadable_ms,
        })
    }
}

/// Makes a clip of `replay`, and then one of each part that was recorded before it with
/// another picture. The error is of such a part: what the key was pressed for is saved.
pub(super) fn save_replay(
    replay: &ReplaySnapshot,
    footage: &Footage,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui: &UiNotifier,
) -> Result<(Vec<SavedClip>, Option<anyhow::Error>)> {
    let about = AboutFootage::now(&footage.game_name, &footage.game_exe);
    let mut clips = vec![save_footage(replay, &about, cfg, paths, ui)?];
    for part in &replay.before {
        let save = std::panic::AssertUnwindSafe(|| save_footage(part, &about, cfg, paths, ui));
        match std::panic::catch_unwind(save).unwrap_or_else(|payload| Err(crashed(payload))) {
            Ok(clip) => clips.push(clip),
            Err(e) => return Ok((clips, Some(e))),
        }
    }
    Ok((clips, None))
}

fn save_footage(
    replay: &ReplaySnapshot,
    about: &AboutFootage,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui: &UiNotifier,
) -> Result<SavedClip> {
    if replay.is_empty() {
        return Err(anyhow::Error::msg(NothingRecorded));
    }
    check_room(replay.size_bytes(), cfg)?;
    let new = NewClip::new(ClipOrigin::Replay, about, about.wall, cfg)?;
    let path = new.path.clone();
    let mux = mux_replay_to_mp4(replay, cfg.audio.track_kbps(), &path)?;
    new.enter(mux, paths, ui).map_err(|e| {
        e.context(NotListed(format!(
            "The clip is saved as {}, but the Library could not take it in. \"Look for lost clips\" in Settings adds it",
            path.display()
        )))
    })
}

/// Writes the footage of `order` as a short film for the window to play ([`proof`]). It does
/// not go in the Library, and nobody is told.
pub(super) fn write_proof(order: ReplayOrder, paths: &LumaClipPaths, cfg: &AppConfig) -> Result<PathBuf> {
    proof::make_proof(&order.wait(WAIT_FOR_NEWEST), paths, cfg)
}

/// Which half of saving a spill failed. Attached to the error as context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SpillSaveStage {
    /// Looking at what the spill file holds, before anything is written.
    Read,
    /// Turning the recorded data into an MP4 file.
    Mux,
    /// Everything after the MP4 exists: thumbnail, catalogue entry.
    Finalize,
}

impl std::fmt::Display for SpillSaveStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Read => "reading the recording",
            Self::Mux => "writing the clip file",
            Self::Finalize => "adding the clip to the library",
        })
    }
}

/// Marks the error that stands for a save which was given up because LumaClip closes. What it
/// was about is still in the file of its recording, and the next start goes on with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LumaClipCloses;

impl std::fmt::Display for LumaClipCloses {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LumaClip is closing")
    }
}

/// What became of a recording: the clips it made, and what stopped that before its end.
#[derive(Default)]
pub(super) struct RecordingSave {
    pub(super) clips: Vec<SavedClip>,
    pub(super) error: Option<anyhow::Error>,
}

/// Saves a manual recording as one clip, or as several when it changed its picture size, codec
/// or HDR state on the way (one file cannot hold both). What an earlier try has saved is
/// skipped, and after an error the next one goes on after the clips that were made here.
///
/// `parts`: where its footage is in the file. `named_after`: the time in the names of the clips.
/// `is_over`: asked before every piece, and when it says so the save ends ([`LumaClipCloses`]).
#[allow(clippy::too_many_arguments)]
pub(super) fn save_recording(
    spill_path: &Path,
    parts: &[SpillPart],
    about: &AboutFootage,
    named_after: DateTime<Utc>,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui: &UiNotifier,
    is_over: &dyn Fn() -> bool,
) -> RecordingSave {
    let all = pieces_in(parts);
    let mut saved = SpillProgress::read_beside(spill_path).among(parts);
    let mut save = RecordingSave {
        clips: Vec::new(),
        error: check_room(bytes_to_save(spill_path), cfg).err(),
    };
    while save.error.is_none() && saved < all {
        let make_next = || -> Result<(SavedClip, usize)> {
            let new = NewClip::new(ClipOrigin::Recording, about, named_after, cfg)?;
            let path = new.path.clone();
            let mux = pieces_from(spill_path, parts, saved)
                .and_then(|pieces| {
                    let closes = || Err(anyhow::Error::msg(LumaClipCloses));
                    let pieces = pieces.map(|piece| if is_over() { closes() } else { piece });
                    mux_gop_reader_to_mp4(all - saved, pieces, cfg.audio.track_kbps(), &path)
                })
                .context(SpillSaveStage::Mux)?;
            let pieces = mux.gops_muxed.max(1);
            let clip = new.enter(mux, paths, ui).inspect_err(|_| {
                // This part is saved again from the recording, which stays. The file would
                // only be left over, one more after each try.
                let _ = std::fs::remove_file(&path);
            });
            Ok((clip.context(SpillSaveStage::Finalize)?, pieces))
        };
        let next = std::panic::catch_unwind(std::panic::AssertUnwindSafe(make_next));
        match next.unwrap_or_else(|payload| Err(crashed(payload))) {
            Ok((clip, pieces)) => {
                saved += pieces;
                let next = parts.iter().find(|part| part.first_gop >= saved);
                // At once, and also after the last one: whatever happens from here on, nobody
                // saves this part a second time.
                SpillProgress {
                    pieces: saved,
                    bytes: next.map_or_else(|| spill_size(spill_path), |part| part.offset),
                }
                .write_beside(spill_path);
                save.clips.push(clip);
            }
            Err(e) => save.error = Some(e),
        }
    }
    save
}

/// Marks the error that stands for a panic in a save. Find it with
/// `err.downcast_ref::<ClipSaveCrashed>()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ClipSaveCrashed;

impl std::fmt::Display for ClipSaveCrashed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the save stopped unexpectedly")
    }
}

pub(super) fn crashed(payload: Box<dyn std::any::Any + Send>) -> anyhow::Error {
    anyhow!("{}", panic_text(payload.as_ref())).context(ClipSaveCrashed)
}

/// Opens the library and runs `insert` (which adds clip `clip_id`), once more after an
/// error: another program may have been at the file. A panic in either comes back as an
/// error marked [`ClipSaveCrashed`], with the clip's row taken out again in case it had been
/// written: the caller then handles it like any failed save (drops the MP4, keeps the
/// recording, tries again later) and gets neither a file the library does not know nor, on
/// the next attempt, the same clip twice.
pub(super) fn add_clip_to_library(
    db_file: &Path,
    clip_id: &str,
    insert: impl Fn(&ClipCatalog) -> Result<()>,
) -> Result<()> {
    let attempt = || {
        let add = || insert(&ClipCatalog::open(db_file)?);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(add))
    };
    let mut added = attempt();
    if let Ok(Err(e)) = &added {
        tracing::warn!("Clip {clip_id} is not in the library yet: {e:#}");
        thread::sleep(Duration::from_millis(500));
        added = attempt();
    }
    added.unwrap_or_else(|payload| {
        // Whatever crashed above may crash here again; that must not get out either.
        let _ = std::panic::catch_unwind(|| {
            if let Ok(catalog) = ClipCatalog::open(db_file) {
                let _ = catalog.remove_entry(clip_id);
            }
        });
        Err(crashed(payload))
    })
}

/// Applies the storage rule ([`ClipCatalog::tidy`]) after `saved` were saved and told. They
/// stay whatever happens, and so do the clips that something is working with. `remove`: how a
/// file goes ([`remover_by_the_rule`] outside tests).
///
/// A courtesy to the clips that were saved: an error or a crash in it must not turn them into
/// a failed save.
pub(super) fn make_room_after_save(
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    saved: &[SavedClip],
    ui: &UiNotifier,
    remove: &mut dyn FnMut(&Path) -> Result<bool>,
) {
    let started = Instant::now();
    let clips_dir = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir;
    if !clips_dir.is_dir() {
        return;
    }
    let tidied = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let rules = TidyRules {
            max_gb: cfg.buffer.max_unstarred_storage_gb,
            keep: &|id| saved.iter().any(|clip| clip.id == id) || ui.clips_in_use.contains(id),
            clips_dir: &clips_dir,
            now: Utc::now(),
        };
        ClipCatalog::open(&paths.db_file)?.tidy(&rules, remove)
    }));
    match tidied.unwrap_or_else(|payload| Err(crashed(payload))) {
        Ok(receipt) => {
            for clip in receipt.removed.iter().filter(|clip| lumaclip_core::is_safe_id(&clip.id)) {
                // What the editor had prepared for it.
                let _ = std::fs::remove_dir_all(paths.previews_dir.join(&clip.id));
            }
            receipt.came_back.iter().for_each(|id| ui.thumbnails.request(id));
            if receipt.changed_the_library() {
                tracing::info!(
                    "Library tidied: {} old clip(s) removed for the storage limit, {} without a file hidden, {} are back",
                    receipt.removed.len(),
                    receipt.missing,
                    receipt.came_back.len()
                );
            }
            if !receipt.removed.is_empty() {
                ui.notify(DaemonUiEvent::LibraryTidied { receipt });
            } else if receipt.changed_the_library() {
                ui.notify(DaemonUiEvent::LibraryChanged { removed: receipt.missing });
            }
        }
        // Stopped half-way. Entries whose file is gone may be out of the library already, so
        // the Library is told to read its list again.
        Err(e) => {
            tracing::warn!("Could not apply the storage limit: {e:#}");
            ui.notify(DaemonUiEvent::LibraryChanged { removed: 0 });
        }
    }
    // Normally a few milliseconds. Long when a drive that holds clips is slow to answer.
    let took = started.elapsed();
    if took >= Duration::from_millis(250) {
        tracing::info!(
            "Checking the library against the storage cap took {} ms",
            took.as_millis()
        );
    }
}
