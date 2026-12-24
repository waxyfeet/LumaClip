//! Screenshots: from the request to the worker thread that writes the picture.

use super::*;

/// Said when a screenshot is asked for while no game (or desktop) is being captured.
pub(super) const SCREENSHOT_NOT_CAPTURING: &str = "nothing is being captured right now";
/// How long a screenshot waits for a frame, and then for the graphics card to copy it out.
pub(super) const SCREENSHOT_STEP_TIMEOUT: Duration = Duration::from_secs(2);
/// Each screenshot being saved holds a full frame in memory (66 MB for 4K HDR).
pub(super) const MAX_SCREENSHOTS_BEING_SAVED: usize = 2;
/// How long [`RecorderHandle::take_screenshot_blocking`] waits: the two steps above plus
/// writing the files, with room for a slow disk.
pub(super) const SCREENSHOT_REPLY_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) type ScreenshotReply = Option<Sender<Result<(String, PathBuf)>>>;

pub(super) struct ScreenshotRequest {
    pub(super) asked_at: Instant,
    pub(super) reply: ScreenshotReply,
}

pub(super) struct ScreenshotInFlight {
    pub(super) grab: PendingFrameGrab,
    pub(super) meta: ScreenshotMeta,
    pub(super) reply: ScreenshotReply,
}

/// Reports a screenshot that was not taken: to whoever waits for it, or, for a hotkey, as
/// a UI event, so the key never does nothing without saying why.
pub(super) fn fail_screenshot(reply: ScreenshotReply, ui_notifier: &UiNotifier, why: &str) {
    tracing::info!("No screenshot taken: {why}");
    match reply {
        Some(tx) => {
            let _ = tx.send(Err(anyhow!("No screenshot taken: {why}")));
        }
        None => ui_notifier.notify(DaemonUiEvent::PipelineError {
            message: format!("No screenshot taken: {why}."),
        }),
    }
}

/// Saves a screenshot whose frame the graphics card has finished copying: reads the
/// pixels, writes the files, adds the library entry, then makes the thumbnail.
pub(super) fn spawn_screenshot_worker(
    shot: ScreenshotInFlight,
    cfg: AppConfig,
    paths: LumaClipPaths,
    ui_notifier: UiNotifier,
    being_saved: Arc<AtomicUsize>,
) -> Option<JoinHandle<()>> {
    being_saved.fetch_add(1, Ordering::Relaxed);
    let counter = being_saved.clone();
    // Whoever waits for a reply gets the outcome there; a hotkey or tray request gets it
    // as a UI event (like Save Replay, so a button in the app is not answered twice).
    let from_hotkey = shot.reply.is_none();
    let spawn_failure_notifier = ui_notifier.clone();
    let spawned = thread::Builder::new()
        .name("lumaclip-screenshot".into())
        .spawn(move || {
            let ScreenshotInFlight { grab, meta, reply } = shot;
            let saved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let frame = grab.finish()?;
                save_screenshot(frame, &meta, &cfg, &paths)
            }))
            .unwrap_or_else(|payload| Err(anyhow!("{}", panic_text(payload.as_ref()))));
            counter.fetch_sub(1, Ordering::Relaxed);

            let record = match saved {
                Ok(record) => record,
                Err(e) => {
                    tracing::error!("Screenshot failed: {e:#}");
                    match reply {
                        Some(tx) => {
                            let _ = tx.send(Err(e.context("Screenshot failed")));
                        }
                        None => ui_notifier.notify(DaemonUiEvent::PipelineError {
                            message: format!("Screenshot failed: {e:#}"),
                        }),
                    }
                    return;
                }
            };
            tracing::info!(
                "Screenshot saved: {} ({}x{}, {})",
                record.file_path.display(),
                record.width,
                record.height,
                if record.is_hdr { "HDR" } else { "SDR" }
            );
            match reply {
                Some(tx) => {
                    let _ = tx.send(Ok((record.id.clone(), record.file_path.clone())));
                }
                None => ui_notifier.notify(DaemonUiEvent::ScreenshotSaved {
                    screenshot_id: record.id.clone(),
                    file_path: record.file_path.to_string_lossy().into_owned(),
                    game_name: record.game_name.clone(),
                    is_hdr: record.is_hdr,
                }),
            }

            // The thumbnail comes last: the screenshot is saved without it.
            let thumb = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                make_screenshot_thumbnail(&record, &cfg, &paths)
            }));
            match thumb {
                Ok(Ok(thumb_path)) => {
                    ui_notifier.notify(DaemonUiEvent::ScreenshotThumbnailReady {
                        screenshot_id: record.id,
                        thumbnail_path: thumb_path.to_string_lossy().into_owned(),
                    })
                }
                Ok(Err(e)) => tracing::warn!("No thumbnail for screenshot {}: {e:#}", record.id),
                Err(_) => tracing::error!("Making the thumbnail of screenshot {} crashed", record.id),
            }
        });
    match spawned {
        Ok(handle) => Some(handle),
        Err(e) => {
            // The closure (and the reply in it) is gone: whoever waits sees the channel close.
            being_saved.fetch_sub(1, Ordering::Relaxed);
            tracing::error!("Could not start the screenshot thread: {e}");
            if from_hotkey {
                spawn_failure_notifier.notify(DaemonUiEvent::PipelineError {
                    message: "Screenshot failed: could not start saving it.".into(),
                });
            }
            None
        }
    }
}
