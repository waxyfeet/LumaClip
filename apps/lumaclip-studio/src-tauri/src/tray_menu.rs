//! What the icon in the notification area says: its tooltip, the lines of its menu, and the
//! question before quitting.

use crate::jobs::JobInfo;
use lumaclip_core::{DaemonTelemetry, HotkeyConfig, Lamp, RecorderHealth, RecorderState};
use lumaclip_daemon::health::clock;

/// What a line of the menu does. The number is what Windows sends back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    Save = 1,
    SaveLast30,
    CopyForDiscord,
    Mark,
    Picture,
    Record,
    OffUntilNextGame,
    RecordAgain,
    InstantReplay,
    Open,
    Quit,
}

impl Choice {
    pub(crate) fn from_id(id: usize) -> Option<Self> {
        use Choice::*;
        [Save, SaveLast30, CopyForDiscord, Mark, Picture, Record, OffUntilNextGame, RecordAgain, InstantReplay, Open, Quit]
            .into_iter()
            .find(|c| *c as usize == id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Line {
    /// How the recorder is doing: grey, not to be clicked.
    Status(String),
    Rule,
    Item {
        choice: Choice,
        text: String,
        /// Shown on the right.
        key: Option<String>,
        enabled: bool,
        ticked: bool,
    },
}

/// The clip that "Copy the last 0:30" is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewestClip {
    pub(crate) title: String,
    pub(crate) secs: u32,
}

/// The seconds "Save the last 0:30" and the copy for Discord are about.
pub(crate) const SHORT_SECS: u32 = 30;

/// The menu, from top to bottom. `recording`: the user started a recording that runs until
/// it is stopped.
pub(crate) fn lines(
    status: &DaemonTelemetry,
    keys: &HotkeyConfig,
    newest: Option<&NewestClip>,
    recording: bool,
) -> Vec<Line> {
    let health = &status.health;
    let ready = match health.lamp {
        _ if !status.replay_enabled => 0,
        // The light counts a few seconds less than the chosen length as the whole of it.
        Lamp::Recording => health.target_secs,
        _ => health.ready_secs,
    };
    let capturing = matches!(status.state, RecorderState::Buffering | RecorderState::ManualRecording);
    let paused = status.state == RecorderState::Paused;

    let item = |choice, text: String, enabled| Line::Item { choice, text, key: None, enabled, ticked: false };
    let with_key = |line, combo: Option<&str>| match line {
        Line::Item { choice, text, enabled, ticked, .. } => Line::Item {
            choice,
            text,
            key: combo.map(str::trim).filter(|c| !c.is_empty()).map(str::to_string),
            enabled,
            ticked,
        },
        other => other,
    };

    let copy = match newest {
        Some(clip) if clip.secs > SHORT_SECS => {
            format!("Copy the last {} of {} for Discord", clock(SHORT_SECS), shorten(&clip.title, 40))
        }
        Some(clip) => format!("Copy {} for Discord", shorten(&clip.title, 40)),
        None => "Copy the newest clip for Discord".into(),
    };
    let record = match (recording, health.recording_secs) {
        (true, Some(secs)) => format!("Stop recording ({})", clock(secs)),
        (true, None) => "Stop recording".into(),
        (false, _) => "Record until I stop".into(),
    };
    let pause = if paused {
        item(Choice::RecordAgain, "Record again".into(), true)
    } else {
        // Without a game it is off until the next one anyway.
        let running = capturing || status.state == RecorderState::PrivacyBlanked;
        item(Choice::OffUntilNextGame, "Off until the next game".into(), running)
    };

    vec![
        Line::Status(status_text(health, ", ", 100)),
        Line::Rule,
        // With nothing ready the line keeps the length that was chosen, in grey.
        with_key(
            item(
                Choice::Save,
                format!("Save the last {}", clock(if ready > 0 { ready } else { health.target_secs })),
                ready > 0,
            ),
            Some(&keys.save_replay),
        ),
        // Up to 30 seconds the line above saves the same.
        with_key(
            item(
                Choice::SaveLast30,
                format!("Save the last {}", clock(SHORT_SECS)),
                ready > SHORT_SECS,
            ),
            keys.save_last_30.as_deref(),
        ),
        item(Choice::CopyForDiscord, copy, newest.is_some()),
        with_key(item(Choice::Mark, "Mark this moment".into(), capturing), Some(&keys.drop_marker)),
        with_key(item(Choice::Picture, "Take a screenshot".into(), capturing), keys.take_screenshot.as_deref()),
        with_key(
            item(Choice::Record, record, capturing || recording),
            Some(&keys.toggle_manual_record),
        ),
        Line::Rule,
        pause,
        with_key(
            Line::Item {
                choice: Choice::InstantReplay,
                text: "Instant Replay".into(),
                key: None,
                enabled: true,
                ticked: status.replay_enabled,
            },
            keys.toggle_replay.as_deref(),
        ),
        item(Choice::Open, "Open LumaClip".into(), true),
        item(Choice::Quit, "Quit".into(), true),
    ]
}

/// A line as Windows takes it: the key behind a tab stands on the right, and an ampersand
/// would underline the letter after it.
pub(crate) fn as_menu_text(text: &str, key: Option<&str>) -> String {
    let plain = |s: &str| s.replace(|c: char| c.is_control(), " ").replace('&', "&&");
    match key {
        Some(key) => format!("{}\t{}", plain(text), plain(key)),
        None => plain(text),
    }
}

/// What the icon says after Quit, until the last films are written and LumaClip is gone.
pub(crate) fn finishing() -> RecorderHealth {
    RecorderHealth {
        lamp: Lamp::Off,
        title: "LumaClip".into(),
        line: "Finishing ...".into(),
        ..Default::default()
    }
}

/// The answer to whoever wants something from it meanwhile, a second start for example.
pub(crate) const STILL_FINISHING: (&str, &str) = (
    "LumaClip is still finishing",
    "It closes by itself in a moment. You can start it again after that.",
);

/// The tooltip has room for 127 characters as Windows counts them.
pub(crate) fn tooltip(health: &RecorderHealth) -> String {
    status_text(health, "\n", 127)
}

/// Title and line of the light in at most `room` characters as Windows counts them. A long
/// name gives way before what is said about it.
pub(crate) fn status_text(health: &RecorderHealth, between: &str, room: usize) -> String {
    if health.line.is_empty() {
        return shorten(&health.title, room);
    }
    let units = |s: &str| s.encode_utf16().count();
    let line = shorten(&health.line, room.saturating_sub(units(between) + 24));
    let title = shorten(&health.title, room.saturating_sub(units(between) + units(&line)));
    format!("{title}{between}{line}")
}

/// Cuts a text to `room` characters as Windows counts them, with dots where it was cut.
pub(crate) fn shorten(text: &str, room: usize) -> String {
    if text.encode_utf16().count() <= room {
        return text.to_string();
    }
    let mut used = 1;
    let kept: String = text
        .chars()
        .take_while(|c| {
            used += c.len_utf16();
            used <= room
        })
        .collect();
    format!("{}…", kept.trim_end())
}

/// "1 copy is not finished. Quit anyway?", or `None` when nothing would be lost.
pub(crate) fn quit_question(unfinished: &[JobInfo]) -> Option<String> {
    let mut counts = [(0, "copy", "copies"), (0, "post", "posts"), (0, "clip", "clips")];
    for job in unfinished {
        let kind = match job.kind.as_str() {
            "copy_for_discord" => 0,
            "post_to_channel" => 1,
            _ => 2,
        };
        counts[kind].0 += 1;
    }
    let parts: Vec<String> = counts
        .iter()
        .filter(|(n, ..)| *n > 0)
        .map(|(n, one, many)| format!("{n} {}", if *n == 1 { one } else { many }))
        .collect();
    let what = match parts.as_slice() {
        [] => return None,
        [only] => only.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    };
    let are = if unfinished.len() == 1 { "is" } else { "are" };
    Some(format!("{what} {are} not finished. Quit anyway?"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::JobState;

    fn playing(ready_secs: u32) -> DaemonTelemetry {
        DaemonTelemetry {
            state: RecorderState::Buffering,
            replay_enabled: true,
            active_game: Some("Hades II".into()),
            health: RecorderHealth {
                lamp: if ready_secs >= 117 { Lamp::Recording } else { Lamp::Filling },
                ready_secs,
                target_secs: 120,
                title: "Hades II".into(),
                line: "last 2:00 ready".into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn keys() -> HotkeyConfig {
        HotkeyConfig { save_last_30: Some("Alt+F11".into()), ..Default::default() }
    }

    fn clip(title: &str, secs: u32) -> NewestClip {
        NewestClip { title: title.into(), secs }
    }

    /// The menu as one would read it: `( )` cannot be clicked, `[x]` has a tick.
    fn read(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|line| match line {
                Line::Status(text) => format!("({text})"),
                Line::Rule => "-".into(),
                Line::Item { text, key, enabled, ticked, .. } => {
                    let text = match key {
                        Some(key) => format!("{text} | {key}"),
                        None => text.clone(),
                    };
                    let text = if *ticked { format!("[x] {text}") } else { text };
                    if *enabled { text } else { format!("({text})") }
                }
            })
            .collect()
    }

    fn read_menu(status: &DaemonTelemetry, newest: Option<&NewestClip>, recording: bool) -> Vec<String> {
        read(&lines(status, &keys(), newest, recording))
    }

    #[test]
    fn the_menu_while_a_game_is_recorded() {
        let clip = clip("Hades II", 120);
        assert_eq!(
            read_menu(&playing(118), Some(&clip), false),
            [
                "(Hades II, last 2:00 ready)",
                "-",
                "Save the last 2:00 | Alt+F10",
                "Save the last 0:30 | Alt+F11",
                "Copy the last 0:30 of Hades II for Discord",
                "Mark this moment | Alt+F9",
                "Take a screenshot | Alt+F1",
                "Record until I stop | Alt+F8",
                "-",
                "Off until the next game",
                "[x] Instant Replay",
                "Open LumaClip",
                "Quit",
            ]
        );
    }

    #[test]
    fn lines_that_can_do_nothing_are_grey() {
        let mut waiting = playing(0);
        waiting.state = RecorderState::Idle;
        waiting.health.lamp = Lamp::Waiting;
        waiting.active_game = None;
        assert_eq!(
            read_menu(&waiting, None, false)[2..],
            [
                "(Save the last 2:00 | Alt+F10)",
                "(Save the last 0:30 | Alt+F11)",
                "(Copy the newest clip for Discord)",
                "(Mark this moment | Alt+F9)",
                "(Take a screenshot | Alt+F1)",
                "(Record until I stop | Alt+F8)",
                "-",
                "(Off until the next game)",
                "[x] Instant Replay",
                "Open LumaClip",
                "Quit",
            ]
        );
        let mut off = waiting;
        off.replay_enabled = false;
        off.state = RecorderState::Off;
        assert_eq!(read_menu(&off, None, false)[10], "Instant Replay");
    }

    #[test]
    fn what_a_closed_game_left_can_still_be_saved() {
        let mut closed = playing(100);
        closed.state = RecorderState::Idle;
        closed.health.lamp = Lamp::Closed;
        let menu = read_menu(&closed, None, false);
        assert_eq!(menu[2], "Save the last 1:40 | Alt+F10");
        assert_eq!(menu[5], "(Mark this moment | Alt+F9)");
    }

    #[test]
    fn up_to_thirty_seconds_there_is_one_way_to_save() {
        let menu = read_menu(&playing(12), None, false);
        assert_eq!(menu[2], "Save the last 0:12 | Alt+F10");
        assert_eq!(menu[3], "(Save the last 0:30 | Alt+F11)");
        assert_eq!(read_menu(&playing(31), None, false)[3], "Save the last 0:30 | Alt+F11");
    }

    #[test]
    fn a_running_recording_can_be_stopped_also_during_a_pause() {
        let mut status = playing(120);
        status.health.recording_secs = Some(760);
        assert_eq!(read_menu(&status, None, true)[7], "Stop recording (12:40) | Alt+F8");
        status.state = RecorderState::Paused;
        status.health.recording_secs = None;
        let menu = read_menu(&status, None, true);
        assert_eq!(menu[7], "Stop recording | Alt+F8");
        assert_eq!(menu[9], "Record again");
    }

    #[test]
    fn a_short_clip_is_copied_whole() {
        assert_eq!(read_menu(&playing(60), Some(&clip("Boss", 30)), false)[4], "Copy Boss for Discord");
    }

    #[test]
    fn a_key_that_is_not_set_is_not_shown() {
        let keys = HotkeyConfig { drop_marker: "  ".into(), take_screenshot: None, ..Default::default() };
        let menu = read(&lines(&playing(60), &keys, None, false));
        assert_eq!(menu[3], "Save the last 0:30");
        assert_eq!(menu[5], "Mark this moment");
        assert_eq!(menu[6], "Take a screenshot");
    }

    #[test]
    fn every_line_comes_back_as_what_it_does() {
        for line in lines(&playing(60), &keys(), None, false) {
            if let Line::Item { choice, .. } = line {
                assert_eq!(Choice::from_id(choice as usize), Some(choice));
            }
        }
        assert_eq!(Choice::from_id(0), None);
        assert_eq!(Choice::from_id(99), None);
    }

    #[test]
    fn a_name_with_an_ampersand_or_a_tab_stays_one_plain_line() {
        assert_eq!(as_menu_text("Ratchet & Clank\tRift", None), "Ratchet && Clank Rift");
        assert_eq!(as_menu_text("Save", Some("Alt+F10")), "Save\tAlt+F10");
    }

    #[test]
    fn the_tooltip_is_the_title_and_the_line_and_always_fits() {
        let mut health = playing(120).health;
        assert_eq!(tooltip(&health), "Hades II\nlast 2:00 ready");
        // Pairs of units in UTF-16: cutting one in half would leave a broken character.
        health.title = "🎮".repeat(90);
        let tip = tooltip(&health);
        assert!(tip.encode_utf16().count() <= 127, "{}", tip.encode_utf16().count());
        assert!(tip.ends_with("…\nlast 2:00 ready"), "{tip}");
        health.line = "x".repeat(300);
        let tip = tooltip(&health);
        assert!(tip.encode_utf16().count() <= 127);
        assert!(tip.starts_with("🎮🎮🎮"), "{tip}");
        health.line.clear();
        assert!(tooltip(&health).encode_utf16().count() <= 127);
    }

    fn job(kind: &str) -> JobInfo {
        JobInfo {
            id: "j".into(),
            kind: kind.into(),
            clip_ids: Vec::new(),
            webhook_id: None,
            title: String::new(),
            state: JobState::Running,
            stage: String::new(),
            progress: None,
            result: None,
            error: None,
            can_retry: false,
            unsure: false,
            created_ms: 0,
        }
    }

    #[test]
    fn quitting_asks_only_about_what_would_be_lost() {
        assert_eq!(quit_question(&[]), None);
        let ask = |kinds: &[&str]| quit_question(&kinds.iter().map(|k| job(k)).collect::<Vec<_>>()).unwrap();
        assert_eq!(ask(&["copy_for_discord"]), "1 copy is not finished. Quit anyway?");
        assert_eq!(ask(&["copy_for_discord", "copy_for_discord"]), "2 copies are not finished. Quit anyway?");
        assert_eq!(
            ask(&["shrink", "copy_for_discord", "post_to_channel", "save_file"]),
            "1 copy, 1 post and 2 clips are not finished. Quit anyway?"
        );
    }
}
