//! Turns footage into a clip in the Library: replays, manual recordings, and what follows a save.

use super::*;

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

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_replay_save_job(
    snapshotter: RingSnapshotter,
    wait_for_gop: Option<(u64, Duration)>,
    duration_secs: u32,
    game_name: String,
    game_exe: String,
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
                // The partial GOP flushed by the SaveReplay handler travels through the ring
                // I/O thread; give it a moment to be committed so the snapshot includes it.
                if let Some((gop_id, timeout)) = wait_for_gop {
                    if !snapshotter.wait_for_gop(gop_id, timeout) {
                        tracing::warn!(
                            "Save Replay: GOP {gop_id} was not committed to the ring within {} ms; saving what is already buffered",
                            timeout.as_millis()
                        );
                    }
                }
                waited = requested.elapsed();
                execute_replay_save_job(
                    &snapshotter,
                    duration_secs,
                    &game_name,
                    &game_exe,
                    &cfg,
                    &paths,
                    &ui_notifier,
                )
            }));
            let res = attempt.unwrap_or_else(|payload| {
                Err(anyhow!(
                    "the save stopped unexpectedly ({})",
                    panic_text(payload.as_ref())
                ))
            });
            match &res {
                Ok((id, path, dur_ms)) => {
                    // The times before the arrow: the diagnostics export cuts such a line
                    // off at the path (a clip's file name is a window title).
                    tracing::info!(
                        "Saved replay {id} in {} ms ({} ms of it until the newest frames were in the buffer) -> {}",
                        requested.elapsed().as_millis(),
                        waited.as_millis(),
                        path.display()
                    );
                    // The "saving" sign comes down first, naming the clip that takes its
                    // place; then the clip is announced.
                    ticket.saved(id);
                    if notify_event {
                        ui_notifier.notify(DaemonUiEvent::ReplaySaved {
                            clip_id: id.clone(),
                            file_path: path.to_string_lossy().into_owned(),
                            game_name: game_name.clone(),
                            duration_ms: *dur_ms,
                            notes: Vec::new(),
                        });
                    }
                }
                Err(e) => {
                    drop(ticket);
                    tracing::error!("Failed to save replay: {e:#}");
                    if notify_event {
                        ui_notifier.notify(DaemonUiEvent::PipelineError {
                            message: format!("Save replay failed: {e:#}"),
                        });
                    }
                }
            }
            let saved_id = res.as_ref().ok().map(|(id, _, _)| id.clone());
            if let Some(tx) = reply {
                let _ = tx.send(res.map(|(id, path, _)| (id, path)));
            }
            // Last, with everyone told: this looks at every clip's file, and nobody should
            // have to wait for that to learn that their clip is saved.
            if let Some(id) = saved_id {
                make_room_after_save(&cfg, &paths, &id, Some(&ui_notifier));
            }
        }) {
        Ok(h) => Some(h),
        Err(e) => {
            // The ticket went with the thread that never ran, so the "saving" sign is down
            // already. What is still owed is the reason.
            tracing::error!("Could not start the save thread: {e}");
            if let Some(tx) = reply_on_spawn_err {
                let _ = tx.send(Err(anyhow!("Failed to spawn save muxer worker: {e}")));
            } else if notify_event {
                ui_on_spawn_err.notify(DaemonUiEvent::PipelineError {
                    message: format!("Save replay failed: the save could not be started ({e})"),
                });
            }
            None
        }
    }
}

pub(super) fn spawn_manual_save_job(
    spill_path: PathBuf,
    gop_count: usize,
    game_name: String,
    game_exe: String,
    cfg: AppConfig,
    paths: LumaClipPaths,
    ui_notifier: UiNotifier,
) -> Option<JoinHandle<()>> {
    // Said here, on the thread that stopped the recording: its save is on the way.
    let ticket = ui_notifier.begin_save(SaveKind::Recording, &game_name);
    let ui_on_spawn_err = ui_notifier.clone();
    let spill_on_spawn_err = spill_path.clone();
    let spawned = thread::Builder::new()
        .name("lumaclip-save-muxer".into())
        .spawn(move || {
            let _claim = SpillSaveClaim::try_claim(&spill_path);
            // A crash in here ends like a failed save: said out loud, the footage kept.
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                execute_spill_save_job(
                    &spill_path,
                    gop_count,
                    &game_name,
                    &game_exe,
                    &cfg,
                    &paths,
                    &ui_notifier,
                )
            }))
            .unwrap_or_else(|payload| {
                Err(anyhow!(
                    "the save stopped unexpectedly ({})",
                    panic_text(payload.as_ref())
                ))
            });
            match res {
                Ok((id, path, dur_ms)) => {
                    // Only now is the footage safely in an MP4: the spill can go.
                    remove_spill_and_progress(&spill_path);
                    tracing::info!("Saved manual recording {id} -> {}", path.display());
                    ticket.saved(&id);
                    ui_notifier.notify(DaemonUiEvent::ReplaySaved {
                        clip_id: id,
                        file_path: path.to_string_lossy().into_owned(),
                        game_name,
                        duration_ms: dur_ms,
                        notes: Vec::new(),
                    });
                }
                Err(e) => {
                    drop(ticket);
                    // The spill file is the ONLY copy of the recording. Keep it so
                    // `recover_orphaned_manual_spills` can retry the next time capture starts.
                    tracing::error!(
                        "Failed to save manual recording: {e:#} (footage kept at {})",
                        spill_path.display()
                    );
                    ui_notifier.notify(DaemonUiEvent::PipelineError {
                        message: format!(
                            "Failed to save manual recording: {e:#}. Your footage was kept and LumaClip will try to save it again the next time recording starts."
                        ),
                    });
                }
            }
        });
    match spawned {
        Ok(h) => Some(h),
        Err(e) => {
            // The ticket went with the thread that never ran. The recording is still in
            // its spill file, which the next start of the recorder picks up; this used to
            // end without a word.
            tracing::error!(
                "Could not start saving the manual recording: {e} (footage kept at {})",
                spill_on_spawn_err.display()
            );
            ui_on_spawn_err.notify(DaemonUiEvent::PipelineError {
                message: format!(
                    "Failed to save manual recording: the save could not be started ({e}). Your footage was kept and LumaClip will try to save it again the next time recording starts."
                ),
            });
            None
        }
    }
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

pub(super) fn build_unique_clip_dest(
    clip_id: &str,
    game_name: &str,
    cfg: &AppConfig,
) -> Result<(chrono::DateTime<Utc>, PathBuf)> {
    let now = Utc::now();
    let layout = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir);
    ensure_output_folder(&layout.clips_dir, "clips")?;

    let stem = sanitize_clip_stem(game_name);
    let short_id = &clip_id[..8.min(clip_id.len())];
    let filename = format!(
        "{stem}_{}_{short_id}.mp4",
        now.with_timezone(&chrono::Local)
            .format("%Y-%m-%d_%H-%M-%S_%3f")
    );
    Ok((now, layout.clips_dir.join(filename)))
}

pub(super) fn execute_replay_save_job(
    snapshotter: &RingSnapshotter,
    duration_secs: u32,
    game_name: &str,
    game_exe: &str,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui_notifier: &UiNotifier,
) -> Result<(String, PathBuf, u64)> {
    let clip_id = Uuid::new_v4().to_string();
    let (now, mp4_path) = build_unique_clip_dest(&clip_id, game_name, cfg)?;

    // Dispatch on the ring's real backend, not the configured one: after a failed disk-ring
    // open the recorder buffers in RAM while the config still says DiskCircular.
    let mux = match snapshotter.mode() {
        RingStorageMode::DiskCircular => {
            let slots = snapshotter.snapshot_slots(duration_secs)?;
            if slots.is_empty() {
                return Err(anyhow!(
                    "Replay buffer is still filling — try again in 2 seconds"
                ));
            }
            let mux_slots = |slots: Vec<_>| {
                mux_newest_run(
                    slots.len(),
                    |start| {
                        let part = slots[start..].to_vec();
                        mux_gop_reader_to_mp4(
                            part.len(),
                            || {
                                // One open file and one buffer per pass over the replay.
                                let mut reader = snapshotter.slot_reader()?;
                                Ok(part
                                    .clone()
                                    .into_iter()
                                    .map(move |slot| reader.read(&slot)))
                            },
                            cfg.audio.aac_bitrate_kbps,
                            &mp4_path,
                        )
                    },
                    |mux| mux.gops_muxed,
                )
            };
            match mux_slots(slots) {
                Ok(mux) => mux,
                Err(first_err) => {
                    // The recorder keeps writing while a save reads: on a nearly full ring
                    // the oldest slot of the snapshot can be overwritten before it is read.
                    // A fresh snapshot no longer contains that slot, so try once more.
                    tracing::warn!("Replay save failed ({first_err:#}); retrying with a fresh snapshot");
                    let slots = snapshotter.snapshot_slots(duration_secs)?;
                    if slots.is_empty() {
                        return Err(first_err);
                    }
                    mux_slots(slots)?
                }
            }
        }
        RingStorageMode::RamOnly => {
            let gops = snapshotter.snapshot_last(duration_secs)?;
            if gops.is_empty() {
                return Err(anyhow!(
                    "Replay buffer is still filling — try again in 2 seconds"
                ));
            }
            mux_newest_run(
                gops.len(),
                |start| {
                    mux_gop_reader_to_mp4(
                        gops.len() - start,
                        || Ok(gops[start..].iter().cloned().map(Ok)),
                        cfg.audio.aac_bitrate_kbps,
                        &mp4_path,
                    )
                },
                |mux| mux.gops_muxed,
            )?
        }
    };

    finalize_saved_clip(
        clip_id,
        now,
        mp4_path,
        mux,
        game_name,
        game_exe,
        cfg,
        paths,
        ui_notifier,
    )
}

/// A replay is about the newest footage. The muxer ends a file where the recording changes
/// size, codec or HDR state, so when the buffer spans such a change the file is written
/// again from that point, until it holds the newest run. `mux(start)` muxes the GOPs from
/// index `start` on and `muxed` says how many of them the file took.
pub(super) fn mux_newest_run<R>(
    total: usize,
    mut mux: impl FnMut(usize) -> Result<R>,
    muxed: impl Fn(&R) -> usize,
) -> Result<R> {
    let mut start = 0usize;
    loop {
        let res = mux(start)?;
        let taken = muxed(&res);
        if taken == 0 || start + taken >= total {
            return Ok(res);
        }
        start += taken;
    }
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

/// Saves a manual-recording spill as one clip, or as several when the recording changed
/// resolution, codec or HDR state part-way (the muxer ends a file there). Returns the first
/// clip saved by this call. On an error the spill is left for a retry, which continues
/// after the parts that are already saved.
pub(super) fn execute_spill_save_job(
    spill_path: &Path,
    gop_count: usize,
    game_name: &str,
    game_exe: &str,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui_notifier: &UiNotifier,
) -> Result<(String, PathBuf, u64)> {
    let mut saved_gops = read_spill_progress(spill_path).min(gop_count);
    let mut first: Option<(String, PathBuf, u64)> = None;

    while saved_gops < gop_count {
        let skip = saved_gops;
        let clip_id = Uuid::new_v4().to_string();
        let (now, mp4_path) = build_unique_clip_dest(&clip_id, game_name, cfg)?;
        // `take`: recovery passes the number of intact records so a spill cut short by a
        // crash still yields everything recorded before the damaged tail.
        let mux = mux_gop_reader_to_mp4(
            gop_count - skip,
            || Ok(GopSpillIter::open_skipping(spill_path, skip)?.take(gop_count - skip)),
            cfg.audio.aac_bitrate_kbps,
            &mp4_path,
        )
        .context(SpillSaveStage::Mux)?;
        let muxed = mux.gops_muxed.max(1);
        let written_mp4 = mp4_path.clone();
        match finalize_saved_clip(
            clip_id,
            now,
            mp4_path,
            mux,
            game_name,
            game_exe,
            cfg,
            paths,
            ui_notifier,
        ) {
            Ok(saved) => {
                make_room_after_save(cfg, paths, &saved.0, None);
                saved_gops += muxed;
                // Also after the last part: if the caller then cannot remove the spill,
                // the next start sees that everything in it is saved already.
                write_spill_progress(spill_path, saved_gops);
                first.get_or_insert(saved);
            }
            Err(e) => {
                // The spill is kept and this part will be muxed again, so drop the
                // uncatalogued MP4 instead of leaving a full-size orphan on every retry.
                let _ = std::fs::remove_file(&written_mp4);
                return Err(e.context(SpillSaveStage::Finalize));
            }
        }
    }
    first.ok_or_else(|| anyhow!("This recording was already saved"))
}

/// Marks the error that stands for a panic while a finished clip was being added to the
/// library. Find it with `err.downcast_ref::<ClipSaveCrashed>()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ClipSaveCrashed;

impl std::fmt::Display for ClipSaveCrashed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("adding the clip to the library stopped unexpectedly")
    }
}

/// Opens the library and runs `insert` (which adds clip `clip_id`). A panic in either
/// comes back as an error marked [`ClipSaveCrashed`], with the clip's row taken out again
/// in case it had been written: the caller then handles it like any failed save (drops
/// the MP4, keeps the recording, tries again later) and gets neither a file the library
/// does not know nor, on the next attempt, the same clip twice.
pub(super) fn add_clip_to_library(
    db_file: &Path,
    clip_id: &str,
    insert: impl FnOnce(&ClipCatalog) -> Result<()>,
) -> Result<ClipCatalog> {
    let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = ClipCatalog::open(db_file)?;
        insert(&catalog)?;
        Ok(catalog)
    }));
    match attempt {
        Ok(result) => result,
        Err(payload) => {
            // Whatever crashed above may crash here again; that must not get out either.
            let _ = std::panic::catch_unwind(|| {
                if let Ok(catalog) = ClipCatalog::open(db_file) {
                    let _ = catalog.remove_entry(clip_id);
                }
            });
            Err(anyhow!("{}", panic_text(payload.as_ref())).context(ClipSaveCrashed))
        }
    }
}

/// Applies the storage rule ([`ClipCatalog::tidy`]) after the clip `clip_id` was saved.
/// `announce`: whom to tell when the library changed (or may have changed: the tidying
/// stopped half-way), so that a Library already showing the new clip is read again; `None`
/// when the clip has not been announced yet.
///
/// A courtesy to the clip that was saved: its errors were always ignored, and a crash in it
/// must not turn a saved clip into a failed save.
pub(super) fn make_room_after_save(
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    clip_id: &str,
    announce: Option<&UiNotifier>,
) {
    let started = Instant::now();
    let clips_dir = lumaclip_core::resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir;
    let tidied = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let rules = lumaclip_core::TidyRules {
            max_gb: cfg.buffer.max_unstarred_storage_gb,
            keep: &|id| id == clip_id,
            clips_dir: &clips_dir,
            now: Utc::now(),
        };
        ClipCatalog::open(&paths.db_file)?.tidy(&rules, &mut crate::recycle::remove_by_the_rule)
    }));
    // How many entries went; 0 for "not known", `None` for "none, nothing to say".
    let removed = match tidied {
        Ok(Ok(receipt)) if receipt.changed_the_library() => {
            tracing::info!(
                "After clip {clip_id}: {} old clip(s) removed for the storage limit, {} without a file hidden",
                receipt.removed.len(),
                receipt.missing
            );
            Some(receipt.missing + receipt.removed.len())
        }
        Ok(Ok(_)) => None,
        // Stopped half-way. Entries whose file is gone may be out of the library already
        // (that step is finished before the storage cap is looked at), so the Library is
        // still told to read its list again.
        Ok(Err(e)) => {
            tracing::warn!("Could not check the storage cap after clip {clip_id}: {e:#}");
            Some(0)
        }
        Err(_) => {
            tracing::error!("Pruning the library crashed after clip {clip_id} was saved; the clip is kept");
            Some(0)
        }
    };
    if let (Some(removed), Some(ui)) = (removed, announce) {
        ui.notify(DaemonUiEvent::LibraryChanged { removed });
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

#[allow(clippy::too_many_arguments)]
pub(super) fn finalize_saved_clip(
    clip_id: String,
    now: chrono::DateTime<Utc>,
    mp4_path: PathBuf,
    mux: lumaclip_buffer::MuxResult,
    game_name: &str,
    game_exe: &str,
    cfg: &AppConfig,
    paths: &LumaClipPaths,
    ui_notifier: &UiNotifier,
) -> Result<(String, PathBuf, u64)> {
    let duration_ms = mux.duration_ms;
    let timings = mux.timings;
    let file_mb = mux.file_size_bytes as f64 / 1_000_000.0;
    let library_started = Instant::now();

    // Optimistic Library insert: persist clip immediately after MP4 muxing without blocking on FFmpeg thumbnail!
    let record = ClipRecord {
        id: clip_id.clone(),
        // Shown to the user, so local time (`created_at` stays UTC for ordering).
        title: format!(
            "{game_name} — {}",
            now.with_timezone(&chrono::Local).format("%b %d %H:%M")
        ),
        game_name: game_name.to_string(),
        game_exe: game_exe.to_string(),
        file_path: mp4_path.clone(),
        thumbnail_path: None,
        created_at: now,
        recorded_at: Some(now),
        duration_ms: mux.duration_ms,
        width: mux.width,
        height: mux.height,
        fps: mux.fps,
        codec: mux.codec.into(),
        is_hdr: mux.is_hdr,
        hdr_stats: mux.hdr_stats,
        mastering_display: mux.mastering_display,
        file_size_bytes: mux.file_size_bytes,
        starred: false,
        tracks: mux.tracks,
        markers: mux.markers,
        nit_timeline: mux.nit_timeline,
        ..Default::default()
    };

    // The clip is saved once it is in the library. Making room for it is the caller's
    // next step ([`make_room_after_save`]), after it has said so where someone is waiting.
    drop(add_clip_to_library(&paths.db_file, &clip_id, |catalog| {
        catalog.insert_clip(&record)
    })?);
    // Where the time of the pass that wrote this file went: reading the footage back,
    // writing the file, the drive confirming it, the file getting its name (slow only when
    // a scanner holds the new file), the library. On a slow drive writing and confirming
    // are nearly all of it. A pass that was thrown away (the footage changes format
    // part-way, or a first try failed) is not in these figures; it is in the total that
    // the "Saved replay" line gives.
    tracing::info!(
        "Clip {clip_id}: {file_mb:.0} MB, {:.1} s of footage; read {} ms, written {} ms, drive flush {} ms, named {} ms, library {} ms",
        duration_ms as f64 / 1000.0,
        timings.scan.as_millis(),
        timings.write.as_millis(),
        timings.flush.as_millis(),
        timings.rename.as_millis(),
        library_started.elapsed().as_millis()
    );

    // Generate WebP thumbnail asynchronously and emit ThumbnailReady when done.
    let thumb_clip_id = clip_id.clone();
    let thumb_mp4 = mp4_path.clone();
    let thumb_path = paths.thumbnails_dir.join(format!("{clip_id}.webp"));
    let db_file = paths.db_file.clone();
    let ffmpeg_override = cfg.ffmpeg_path.clone();
    let is_hdr = mux.is_hdr;
    let max_cll = mux.hdr_stats.max_cll;
    let ui_thumb = ui_notifier.clone();
    let _ = thread::Builder::new()
        .name("lumaclip-thumb-gen".into())
        .spawn(move || {
            if generate_tonemapped_thumbnail(
                &thumb_mp4,
                &thumb_path,
                duration_ms,
                is_hdr,
                max_cll,
                ffmpeg_override.as_deref(),
            )
            .is_ok()
            {
                if let Ok(cat) = ClipCatalog::open(&db_file) {
                    if let Err(e) = cat.update_thumbnail_path(&thumb_clip_id, Some(&thumb_path)) {
                        tracing::warn!(
                            "Failed to update thumbnail_path for {thumb_clip_id}: {e:#}"
                        );
                    }
                }
                ui_thumb.notify(DaemonUiEvent::ThumbnailReady {
                    clip_id: thumb_clip_id,
                    thumbnail_path: thumb_path.to_string_lossy().into_owned(),
                });
            }
        });

    Ok((clip_id, mp4_path, duration_ms))
}
