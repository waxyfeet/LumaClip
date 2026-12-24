//! The global keys, on a thread of their own. Windows hands a key press to the thread that
//! claimed the key, and the message loop of an open menu throws it away: this thread shows
//! neither a menu nor a message box.

use crate::{sounds, tray};
use anyhow::{Context, Result};
use lumaclip_core::{HotkeyConfig, RecorderState};
use lumaclip_daemon::hotkeys::{
    self, HK_DROP_MARKER, HK_MANUAL_REC, HK_SAVE_LAST_30, HK_SAVE_REPLAY, HK_TAKE_SCREENSHOT,
    HK_TOGGLE_REPLAY,
};
use lumaclip_daemon::{DaemonUiEvent, RecorderHandle};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, KillTimer, PeekMessageW, PostThreadMessageW, SetTimer, MSG, PM_NOREMOVE, WM_APP,
    WM_HOTKEY, WM_QUIT, WM_TIMER,
};

const RELOAD: u32 = WM_APP + 1;
const LET_GO: u32 = WM_APP + 2;
const TRY_AGAIN: u32 = WM_APP + 3;
/// How often a key that another program has is tried again.
const TRY_AGAIN_EVERY_MS: u32 = 30_000;

/// The thread that has the keys; 0 until it listens.
static THREAD: AtomicU32 = AtomicU32::new(0);
/// A recording that runs until it is stopped is under way.
static RECORDING: AtomicBool = AtomicBool::new(false);

fn tell(message: u32) {
    let thread = THREAD.load(Ordering::Acquire);
    if thread != 0 {
        unsafe {
            let _ = PostThreadMessageW(thread, message, WPARAM(0), LPARAM(0));
        }
    }
}

/// The keys in the settings have changed, or Settings has stopped listening for one.
pub(crate) fn reload() {
    tell(RELOAD);
}

/// Lets go of every key while Settings listens for a new one.
pub(crate) fn let_go() {
    tell(LET_GO);
}

/// Tries once more to get the keys another program had.
pub(crate) fn try_again() {
    tell(TRY_AGAIN);
}

/// Lets go of every key and ends the thread.
pub(crate) fn stop() {
    tell(WM_QUIT);
}

pub(crate) fn set_recording(recording: bool) {
    RECORDING.store(recording, Ordering::Release);
}

pub(crate) fn recording() -> bool {
    RECORDING.load(Ordering::Acquire)
}

pub(crate) fn spawn(recorder: Arc<RecorderHandle>, notices: Sender<DaemonUiEvent>) -> Result<()> {
    std::thread::Builder::new()
        .name("lumaclip-keys".into())
        .spawn(move || unsafe {
            let mut msg = MSG::default();
            // Asking for messages gives the thread its queue; before that they get lost.
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            THREAD.store(GetCurrentThreadId(), Ordering::Release);

            let mut keys = Keys { recorder, notices, missing: false, timer: None, told: None };
            keys.claim(hotkeys::register_hotkeys);
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                match msg.message {
                    WM_HOTKEY => keys.pressed(hotkeys::action_of(msg.wParam.0 as i32)),
                    RELOAD => keys.claim(hotkeys::re_register_hotkeys),
                    LET_GO => {
                        hotkeys::unregister_hotkeys();
                        keys.stop_trying();
                    }
                    TRY_AGAIN | WM_TIMER if keys.missing => keys.claim(hotkeys::retry_hotkeys),
                    _ => {}
                }
            }
            THREAD.store(0, Ordering::Release);
            hotkeys::unregister_hotkeys();
        })
        .context("Could not start the thread for the keys")?;
    Ok(())
}

struct Keys {
    recorder: Arc<RecorderHandle>,
    notices: Sender<DaemonUiEvent>,
    /// Some key could not be claimed, so trying again can help.
    missing: bool,
    timer: Option<usize>,
    /// What the last balloon about the save key said. The same is not said twice.
    told: Option<String>,
}

impl Keys {
    fn claim(&mut self, how: fn(&HotkeyConfig) -> Vec<String>) {
        let keys = self.recorder.config.read().hotkeys.clone();
        let warnings = how(&keys);
        let notice = save_key_notice(&keys, &warnings);
        if let Some(text) = notice.as_ref().filter(|_| notice != self.told) {
            tray::balloon("The key for saving clips does not work", text);
        }
        self.told = notice;
        self.missing = !warnings.is_empty();
        self.recorder.set_hotkey_warnings(warnings);
        tray::look();
        if !self.missing {
            self.stop_trying();
        } else if self.timer.is_none() {
            let id = unsafe { SetTimer(None, 0, TRY_AGAIN_EVERY_MS, None) };
            self.timer = (id != 0).then_some(id);
        }
    }

    fn stop_trying(&mut self) {
        self.missing = false;
        if let Some(id) = self.timer.take() {
            unsafe {
                let _ = KillTimer(None, id);
            }
        }
    }

    fn pressed(&self, action: i32) {
        // The sound comes first: it says that the key arrived, not that it worked.
        let heard = matches!(
            action,
            HK_SAVE_REPLAY | HK_SAVE_LAST_30 | HK_DROP_MARKER | HK_TAKE_SCREENSHOT
        );
        sounds::key_pressed(heard, &self.recorder.config.read().sounds);
        act(action, &self.recorder, &self.notices);
    }
}

/// Does what a key, or the line of the menu that shows it, stands for (`HK_...`). What
/// cannot be done is said: a key that does nothing without a word is a lost clip.
pub(crate) fn act(action: i32, recorder: &Arc<RecorderHandle>, notices: &Sender<DaemonUiEvent>) {
    let refuse = |message: String| {
        let _ = notices.send(DaemonUiEvent::PipelineError { message });
    };
    match action {
        HK_SAVE_REPLAY => recorder.send_save_replay(None),
        HK_SAVE_LAST_30 => recorder.send_save_replay(Some(crate::tray_menu::SHORT_SECS)),
        HK_TAKE_SCREENSHOT => recorder.send_take_screenshot(),
        HK_DROP_MARKER | HK_MANUAL_REC => {
            let state = recorder.telemetry_snapshot().state;
            if let Some(message) = refusal(action, state, recording()) {
                return refuse(message);
            }
            let sent = match action {
                HK_DROP_MARKER => recorder.drop_marker(None),
                _ => recorder.toggle_manual_record(),
            };
            if sent.is_err() {
                refuse(refusal(action, RecorderState::Off, false).unwrap_or_default());
            }
        }
        HK_TOGGLE_REPLAY => {
            let on = !recorder.telemetry_snapshot().replay_enabled;
            in_background(recorder, move |recorder| recorder.set_replay_enabled(on));
        }
        _ => {}
    }
}

/// Runs what may take a while (the recorder stops, a file is written) away from the thread
/// that asked for it.
pub(crate) fn in_background(
    recorder: &Arc<RecorderHandle>,
    work: impl FnOnce(&RecorderHandle) -> Result<()> + Send + 'static,
) {
    let recorder = Arc::clone(recorder);
    let _ = std::thread::Builder::new()
        .name("lumaclip-tray-command".into())
        .spawn(move || {
            if let Err(e) = work(&recorder) {
                tracing::warn!("The recorder did not do what was asked: {e:#}");
            }
        });
}

/// Why this key would do nothing now, in the words of the balloon. `None`: hand it to the
/// recorder, which answers the rest itself.
fn refusal(action: i32, state: RecorderState, recording: bool) -> Option<String> {
    let why = match state {
        RecorderState::Off => "Instant Replay is off. Turn it on first.",
        RecorderState::Paused => {
            "LumaClip is off until the next game. Choose \"Record again\" in its menu next to the clock first."
        }
        RecorderState::PrivacyBlanked => "a private window is on screen, so nothing is recorded.",
        RecorderState::Idle => "no game is being recorded.",
        RecorderState::Buffering | RecorderState::ManualRecording => return None,
    };
    match action {
        HK_DROP_MARKER => Some(format!("Nothing to mark: {why}")),
        // One that is running can always be stopped.
        HK_MANUAL_REC if !recording && state != RecorderState::Idle => {
            Some(format!("The recording did not start: {why}"))
        }
        _ => None,
    }
}

/// What the balloon says when there is no key to save with. The warnings name the action
/// first.
fn save_key_notice(keys: &HotkeyConfig, warnings: &[String]) -> Option<String> {
    let missing = warnings
        .iter()
        .any(|w| w.starts_with("Save") && !w.starts_with("Save the last"));
    let combo = keys.save_replay.trim();
    missing.then(|| {
        if hotkeys::parse_hotkey(combo).is_some() {
            format!("{combo} is taken by another program. Close that program, or choose another key in Settings.")
        } else {
            "There is no key LumaClip can use. Choose one in Settings.".into()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_that_would_do_nothing_says_why() {
        let mark = |state| refusal(HK_DROP_MARKER, state, false);
        let record = |state| refusal(HK_MANUAL_REC, state, false);
        assert_eq!(mark(RecorderState::Buffering), None);
        assert_eq!(record(RecorderState::Buffering), None);
        assert_eq!(
            record(RecorderState::Off).as_deref(),
            Some("The recording did not start: Instant Replay is off. Turn it on first.")
        );
        assert!(record(RecorderState::Paused).unwrap().contains("Record again"));
        assert!(record(RecorderState::PrivacyBlanked).is_some());
        for state in [RecorderState::Off, RecorderState::Idle, RecorderState::Paused] {
            assert!(mark(state).unwrap().starts_with("Nothing to mark: "));
        }
        assert_eq!(record(RecorderState::Idle), None, "the recorder says itself that no game runs");
    }

    #[test]
    fn a_recording_can_be_stopped_whatever_the_recorder_is_doing() {
        for state in [RecorderState::Paused, RecorderState::PrivacyBlanked, RecorderState::Off] {
            assert_eq!(refusal(HK_MANUAL_REC, state, true), None, "{state:?}");
        }
    }

    #[test]
    fn only_a_missing_save_key_is_worth_a_balloon() {
        let keys = HotkeyConfig::default();
        let notice = |warning: &str| save_key_notice(&keys, &[warning.to_string()]);
        for warning in [
            "Save clip: Alt+F10 is taken by another program. Close it or choose another key",
            "Save Replay (Alt+F10) registration conflict (already claimed by another application): 0x80070581",
        ] {
            assert_eq!(
                notice(warning).as_deref(),
                Some("Alt+F10 is taken by another program. Close that program, or choose another key in Settings.")
            );
        }
        for warning in [
            "Save the last 30 seconds: Alt+F11 is taken by another program. Close it or choose another key",
            "Take a picture: Alt+F1 is taken by another program. Close it or choose another key",
            "Drop Highlight Pin (Alt+F10) duplicates Save Replay — assign distinct hotkeys in Settings",
        ] {
            assert_eq!(notice(warning), None, "{warning}");
        }
        assert_eq!(save_key_notice(&keys, &[]), None);
        let broken = HotkeyConfig { save_replay: "Alt+".into(), ..Default::default() };
        let text = save_key_notice(&broken, &["Save clip: could not read the key 'Alt+'".into()]);
        assert!(text.unwrap().contains("Choose one in Settings"));
    }
}
