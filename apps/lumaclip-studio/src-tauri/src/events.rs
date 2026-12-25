//! What the recorder reports, passed on: to the window, to the ear, as a balloon.

use crate::commands::library::NotDeleted;
use crate::{keys, sounds, tray, tray_menu};
use anyhow::{Context, Result};
use lumaclip_core::{DaemonTelemetry, RecorderState, SaveInProgress, TidyReceipt};
use lumaclip_daemon::{health::clock, DaemonUiEvent, RecorderHandle};
use serde::Serialize;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use tauri::{AppHandle, Emitter};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecorderEventPayload {
    ReplaySaved {
        clip_id: String,
        file_path: String,
        game_name: String,
        duration_ms: u64,
        notes: Vec<String>,
        /// It is of the test at the first start, and only shows the desktop.
        trial: bool,
    },
    /// A save was asked for and there was nothing to save.
    NothingToSave {
        message: String,
    },
    /// The storage rule removed clips; the receipt lists them.
    LibraryTidied {
        receipt: TidyReceipt,
    },
    /// Clips that could not be deleted when the time for Undo was over: they are back.
    ClipsKept {
        kept: Vec<NotDeleted>,
    },
    ThumbnailReady {
        clip_id: String,
        thumbnail_path: String,
    },
    ScreenshotSaved {
        screenshot_id: String,
        file_path: String,
        game_name: String,
        is_hdr: bool,
    },
    ScreenshotThumbnailReady {
        screenshot_id: String,
        thumbnail_path: String,
    },
    MarkerDropped {
        label: String,
    },
    ManualRecordToggled {
        recording: bool,
    },
    ReplayToggled {
        enabled: bool,
    },
    StatusChanged,
    PipelineError {
        message: String,
    },
    /// A save is under way: the same record the telemetry lists it with. One `SaveEnded`
    /// with its id follows.
    SaveStarted {
        save: SaveInProgress,
    },
    /// That save is over; `clip_id` is the clip it made, null when it made none.
    SaveEnded {
        save_id: String,
        clip_id: Option<String>,
    },
}

/// Starts the thread that everything the recorder reports goes through, one after the
/// other. It never waits for the taskbar or for the sound device.
pub(crate) fn spawn(app: AppHandle, recorder: Arc<RecorderHandle>, events: Receiver<DaemonUiEvent>) -> Result<()> {
    std::thread::Builder::new()
        .name("lumaclip-events".into())
        .spawn(move || {
            while let Ok(event) = events.recv() {
                pass_on(&app, &recorder, event);
            }
        })
        .context("Could not start the thread for the recorder's reports")?;
    Ok(())
}

fn pass_on(app: &AppHandle, recorder: &RecorderHandle, event: DaemonUiEvent) {
    match &event {
        DaemonUiEvent::ReloadHotkeys | DaemonUiEvent::HotkeysSuspended { suspended: false } => return keys::reload(),
        DaemonUiEvent::HotkeysSuspended { suspended: true } => return keys::let_go(),
        DaemonUiEvent::ManualRecordToggled { recording } => keys::set_recording(*recording),
        _ => {}
    }
    let status = recorder.telemetry_snapshot();
    if status.state == RecorderState::Off {
        // A recorder that died says no "stopped" of its own.
        keys::set_recording(false);
    }
    let (sounds, announce) = {
        let settings = recorder.config.read();
        (settings.sounds.clone(), settings.show_save_toast)
    };
    sounds::answer(&event, &sounds);
    let balloon = balloon_for(&event, &status, announce);
    let look = matches!(
        event,
        DaemonUiEvent::StatusChanged
            | DaemonUiEvent::ReplayToggled { .. }
            | DaemonUiEvent::ManualRecordToggled { .. }
            | DaemonUiEvent::PipelineError { .. }
    );
    tell_window(app, event);
    if let Some((title, body)) = balloon {
        tray::balloon(title, &body);
    }
    if look {
        tray::look();
    }
}

fn tell_window(app: &AppHandle, event: DaemonUiEvent) {
    use RecorderEventPayload as Out;
    let out = match event {
        DaemonUiEvent::ReloadHotkeys | DaemonUiEvent::HotkeysSuspended { .. } => return,
        // The signal the library's own check against the files sends when entries went: the
        // Library reads its list again.
        DaemonUiEvent::LibraryChanged { removed } => {
            let _ = app.emit("library-reconciled", removed);
            return;
        }
        DaemonUiEvent::LibraryTidied { receipt } => {
            let removed = receipt.removed.len() + receipt.missing;
            let _ = app.emit("recorder-event", Out::LibraryTidied { receipt });
            let _ = app.emit("library-reconciled", removed);
            return;
        }
        DaemonUiEvent::ReplaySaved { clip_id, file_path, game_name, duration_ms, notes, trial } => {
            Out::ReplaySaved { clip_id, file_path, game_name, duration_ms, notes, trial }
        }
        DaemonUiEvent::NothingToSave { message } => Out::NothingToSave { message },
        DaemonUiEvent::SaveStarted { save_id, kind, game_name } => {
            Out::SaveStarted { save: SaveInProgress { save_id, kind, game_name } }
        }
        DaemonUiEvent::SaveEnded { save_id, clip_id } => Out::SaveEnded { save_id, clip_id },
        DaemonUiEvent::ScreenshotSaved { screenshot_id, file_path, game_name, is_hdr } => {
            Out::ScreenshotSaved { screenshot_id, file_path, game_name, is_hdr }
        }
        DaemonUiEvent::ScreenshotThumbnailReady { screenshot_id, thumbnail_path } => {
            Out::ScreenshotThumbnailReady { screenshot_id, thumbnail_path }
        }
        DaemonUiEvent::ThumbnailReady { clip_id, thumbnail_path } => Out::ThumbnailReady { clip_id, thumbnail_path },
        DaemonUiEvent::MarkerDropped { label } => Out::MarkerDropped { label },
        DaemonUiEvent::ManualRecordToggled { recording } => Out::ManualRecordToggled { recording },
        DaemonUiEvent::ReplayToggled { enabled } => Out::ReplayToggled { enabled },
        DaemonUiEvent::StatusChanged => Out::StatusChanged,
        DaemonUiEvent::PipelineError { message } => Out::PipelineError { message },
    };
    let _ = app.emit("recorder-event", out);
}

/// Title and text of the balloon for an event. `announce`: the setting for good news.
/// What went wrong is always told: with the window closed there is no other place for it.
/// So are clips that are gone for good.
fn balloon_for(event: &DaemonUiEvent, status: &DaemonTelemetry, announce: bool) -> Option<(&'static str, String)> {
    match event {
        DaemonUiEvent::LibraryTidied { receipt } => return Some(("Deleted to make room", gone_for_good(receipt)?)),
        DaemonUiEvent::PipelineError { message } => return Some(("LumaClip", message.clone())),
        DaemonUiEvent::NothingToSave { message } => return Some(("Nothing to save", message.clone())),
        _ if !announce => return None,
        _ => {}
    }
    let game = || status.active_game.clone().unwrap_or_default();
    Some(match event {
        DaemonUiEvent::ReplaySaved { game_name, duration_ms, notes, .. } => {
            let mut text = format!("{game_name}, {}", clock(((duration_ms + 500) / 1000) as u32));
            for note in notes {
                text.push('\n');
                text.push_str(note);
            }
            ("Clip saved", text)
        }
        DaemonUiEvent::ScreenshotSaved { game_name, .. } => ("Picture saved", game_name.clone()),
        DaemonUiEvent::MarkerDropped { .. } => ("Moment marked", game()),
        DaemonUiEvent::ManualRecordToggled { recording: true } => ("Recording until you stop it", game()),
        DaemonUiEvent::ManualRecordToggled { recording: false } => ("Recording stopped", "It is being saved.".into()),
        DaemonUiEvent::ReplayToggled { enabled: true } => {
            ("Instant Replay is on", tray_menu::status_text(&status.health, ", ", 250))
        }
        DaemonUiEvent::ReplayToggled { enabled: false } => {
            ("Instant Replay is off", "Nothing is being recorded.".into())
        }
        _ => return None,
    })
}

/// The clips that the storage rule could not move to the Recycle Bin. `None`: they are all
/// in it, and the Library says so when it is looked at.
fn gone_for_good(receipt: &TidyReceipt) -> Option<String> {
    let mut clips = receipt.removed.iter().filter(|clip| clip.for_good);
    let first = &clips.next()?.title;
    let which = match clips.count() {
        0 => format!("\"{first}\" was"),
        more => format!("\"{first}\" and {more} more were"),
    };
    Some(format!("{which} deleted for good: the drive is nearly full, or has no Recycle Bin."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(notes: &[&str]) -> DaemonUiEvent {
        DaemonUiEvent::ReplaySaved {
            clip_id: "c".into(),
            file_path: r"C:\Clips\Hades_II_1.mp4".into(),
            game_name: "Hades II".into(),
            duration_ms: 119_700,
            notes: notes.iter().map(|n| n.to_string()).collect(),
            trial: false,
        }
    }

    fn balloon(event: &DaemonUiEvent, announce: bool) -> Option<(&'static str, String)> {
        let status = DaemonTelemetry { active_game: Some("Hades II".into()), ..Default::default() };
        balloon_for(event, &status, announce)
    }

    #[test]
    fn a_saved_clip_is_announced_with_what_the_player_should_know_about_it() {
        assert_eq!(balloon(&saved(&[]), true), Some(("Clip saved", "Hades II, 2:00".into())));
        assert_eq!(
            balloon(&saved(&["without your voice"]), true),
            Some(("Clip saved", "Hades II, 2:00\nwithout your voice".into()))
        );
    }

    #[test]
    fn failures_are_told_also_when_good_news_is_switched_off() {
        let error = DaemonUiEvent::PipelineError { message: "Save replay failed: the disk is full".into() };
        let nothing = DaemonUiEvent::NothingToSave { message: "The recording has only just started.".into() };
        for announce in [true, false] {
            assert_eq!(balloon(&error, announce).unwrap().1, "Save replay failed: the disk is full");
            assert_eq!(balloon(&nothing, announce).unwrap().0, "Nothing to save");
        }
        for good in [
            saved(&[]),
            DaemonUiEvent::MarkerDropped { label: "Highlight Pin in Hades II".into() },
            DaemonUiEvent::ManualRecordToggled { recording: true },
            DaemonUiEvent::ReplayToggled { enabled: false },
        ] {
            assert!(balloon(&good, true).is_some());
            assert_eq!(balloon(&good, false), None);
        }
    }

    #[test]
    fn clips_that_are_gone_for_good_are_told_whatever_the_settings_say() {
        let tidied = |clips: &[(&str, bool)]| DaemonUiEvent::LibraryTidied {
            receipt: TidyReceipt {
                removed: clips
                    .iter()
                    .map(|(title, for_good)| lumaclip_core::TidiedClip {
                        id: "c".into(),
                        title: title.to_string(),
                        game_name: "Hades II".into(),
                        recorded_at: Default::default(),
                        file_size_bytes: 1,
                        for_good: *for_good,
                    })
                    .collect(),
                ..Default::default()
            },
        };
        let why = "deleted for good: the drive is nearly full, or has no Recycle Bin.";
        for announce in [true, false] {
            let one = balloon(&tidied(&[("In the bin", false), ("Boss", true)]), announce);
            assert_eq!(one, Some(("Deleted to make room", format!("\"Boss\" was {why}"))));
            let three = balloon(&tidied(&[("Boss", true), ("Second", true), ("Third", true)]), announce);
            assert_eq!(three.unwrap().1, format!("\"Boss\" and 2 more were {why}"));
            // From the Recycle Bin they can be taken back: the Library tells that later.
            assert_eq!(balloon(&tidied(&[("In the bin", false)]), announce), None);
        }
    }

    #[test]
    fn what_is_not_news_gets_no_balloon() {
        for quiet in [
            DaemonUiEvent::StatusChanged,
            DaemonUiEvent::SaveEnded { save_id: "s".into(), clip_id: None },
            DaemonUiEvent::LibraryChanged { removed: 3 },
        ] {
            assert_eq!(balloon(&quiet, true), None);
        }
    }

    /// The window reads these by name (`RecorderUiEvent` in src/types.ts).
    #[test]
    fn the_save_events_reach_the_window_in_the_shape_it_reads() {
        let started = RecorderEventPayload::SaveStarted {
            save: SaveInProgress {
                save_id: "s1".into(),
                kind: lumaclip_core::SaveKind::Replay,
                game_name: "Elden Ring".into(),
            },
        };
        assert_eq!(
            serde_json::to_value(&started).unwrap(),
            serde_json::json!({
                "kind": "save_started",
                "save": { "save_id": "s1", "kind": "replay", "game_name": "Elden Ring" }
            })
        );
        let ended = |clip_id: Option<&str>| {
            serde_json::to_value(RecorderEventPayload::SaveEnded {
                save_id: "s1".into(),
                clip_id: clip_id.map(str::to_string),
            })
            .unwrap()
        };
        assert_eq!(
            ended(Some("c1")),
            serde_json::json!({ "kind": "save_ended", "save_id": "s1", "clip_id": "c1" })
        );
        assert_eq!(
            ended(None),
            serde_json::json!({ "kind": "save_ended", "save_id": "s1", "clip_id": null })
        );
    }
}
