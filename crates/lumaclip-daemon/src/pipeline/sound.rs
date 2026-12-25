//! The sound tracks of the recording. The audio crate records each on a thread of its own;
//! here they are opened, changed and closed, and never one because of another.

use super::*;
use lumaclip_core::config::AudioConfig;

/// Some ten seconds of one track. The recorder takes what is there with every picture.
const PACKETS_HELD: usize = 512;

pub(super) struct Sound {
    wanted: Vec<AudioConfig>,
    tracks: Vec<Track>,
    is_on: bool,
    game_pid: u32,
}

struct Track {
    settings: AudioConfig,
    manager: AudioCaptureManager,
    /// Of this track alone: what an old one still sends after it was replaced goes nowhere.
    packets: Receiver<EncodedAudioPacket>,
    /// For how many seconds of the recording it has had nothing to record, but should have.
    without_secs: u32,
}

impl Sound {
    pub(super) fn new(cfg: &AudioConfig) -> Self {
        Self { wanted: tracks_of(cfg), tracks: Vec::new(), is_on: false, game_pid: 0 }
    }

    /// Opens a track anew when its settings have changed, and leaves the others alone.
    pub(super) fn follow(&mut self, cfg: &AudioConfig) {
        self.wanted = tracks_of(cfg);
        if self.is_on {
            self.open();
        }
    }

    /// Nothing is listened to before there is something to record, nor while nothing is.
    pub(super) fn record(&mut self, on: bool) {
        if std::mem::replace(&mut self.is_on, on) == on {
            return;
        }
        if on {
            self.open();
        }
        for track in &self.tracks {
            track.manager.set_capturing(on);
        }
    }

    /// The game whose sound is recorded, 0 for none.
    pub(super) fn listen_to(&mut self, game_pid: u32) {
        self.game_pid = game_pid;
        for track in &self.tracks {
            track.manager.set_active_game_pid(game_pid);
        }
    }

    fn open(&mut self) {
        let (kept, old) = std::mem::take(&mut self.tracks)
            .into_iter()
            .partition(|track: &Track| self.wanted.contains(&track.settings));
        self.tracks = kept;
        for settings in &self.wanted {
            if self.tracks.iter().any(|track| track.settings == *settings) {
                continue;
            }
            let (tx, packets) = bounded(PACKETS_HELD);
            match AudioCaptureManager::start(settings, tx) {
                Ok(manager) => {
                    manager.set_active_game_pid(self.game_pid);
                    let before = old.iter().find(|old| old.name() == manager.track_names().first());
                    let without_secs = before.map_or(0, |before| before.without_secs);
                    let settings = settings.clone();
                    self.tracks.push(Track { settings, manager, packets, without_secs });
                }
                Err(e) => tracing::error!("A sound track cannot be recorded: {e:#}"),
            }
        }
        close(old);
    }

    /// What was heard since the last time. `only_the_game`: its own sound, and nothing at all
    /// while that cannot be had by itself.
    pub(super) fn packets(&self, only_the_game: bool) -> impl Iterator<Item = EncodedAudioPacket> + '_ {
        let mut lanes = self.tracks.iter().flat_map(|track| track.manager.lanes());
        let is_alone = only_the_game && lanes.any(|lane| is_the_game_alone(self.game_pid, &lane));
        // What is left out has to be taken from the tracks all the same.
        let packets = self.tracks.iter().flat_map(|track| track.packets.try_iter());
        packets.filter(move |packet| !only_the_game || (is_alone && &*packet.track_name == "Game"))
    }

    pub(super) fn peak_db(&self) -> f32 {
        self.tracks.iter().map(|track| track.manager.active_peak_db()).fold(-96.0, f32::max)
    }

    /// What the tracks are doing. To be asked once for every second that is recorded.
    pub(super) fn look(&mut self) -> Vec<LaneStatus> {
        let mut lanes = Vec::with_capacity(self.tracks.len());
        for track in &mut self.tracks {
            for lane in track.manager.lanes() {
                track.without_secs = without_secs(track.without_secs, &lane);
                lanes.push(lane);
            }
        }
        lanes
    }

    /// The tracks that had nothing to record in the last `secs` of the recording, as they
    /// stand after "without".
    pub(super) fn missing_in(&self, secs: u32) -> Vec<String> {
        self.tracks
            .iter()
            .filter(|track| is_missing_in(track.without_secs, secs))
            .filter_map(|track| Some(after_without(track.name()?).to_string()))
            .collect()
    }
}

impl Track {
    fn name(&self) -> Option<&String> {
        self.manager.track_names().first()
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        close(std::mem::take(&mut self.tracks));
    }
}

/// Closing a track waits for its thread, and that for its device.
fn close(tracks: Vec<Track>) {
    if !tracks.is_empty() {
        let _ = thread::Builder::new()
            .name("lumaclip-audio-end".into())
            .spawn(move || drop(tracks));
    }
}

/// The settings of every track that is on, each with nothing in it that is about another.
fn tracks_of(cfg: &AudioConfig) -> Vec<AudioConfig> {
    let none = AudioConfig {
        capture_game_track: false,
        capture_voice_track: false,
        capture_mic_track: false,
        capture_other_desktop_track: false,
        voice_app_executables: Vec::new(),
        mic_device_id: None,
        aac_bitrate_kbps: cfg.track_kbps(),
        ..AudioConfig::default()
    };
    let programs = || cfg.voice_app_executables.clone();
    [
        cfg.capture_game_track.then(|| AudioConfig { capture_game_track: true, ..none.clone() }),
        cfg.capture_voice_track.then(|| AudioConfig {
            capture_voice_track: true,
            voice_app_executables: programs(),
            ..none.clone()
        }),
        cfg.capture_mic_track.then(|| AudioConfig {
            capture_mic_track: true,
            mic_device_id: cfg.mic_device_id.clone(),
            ..none.clone()
        }),
        // Without a game this one leaves the voice chat out.
        cfg.capture_other_desktop_track.then(|| AudioConfig {
            capture_other_desktop_track: true,
            voice_app_executables: programs(),
            ..none.clone()
        }),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Whether this is the track of the game, and it hears nothing else. Where the sound of the
/// game cannot be had by itself, and where there is no game, it takes that of the whole PC.
fn is_the_game_alone(game_pid: u32, lane: &LaneStatus) -> bool {
    game_pid != 0 && lane.name == "Game" && lane.recording && lane.problem.is_none()
}

/// Nobody in a voice chat is no fault: only a track with a problem goes without.
fn without_secs(before: u32, lane: &LaneStatus) -> u32 {
    if lane.recording || lane.problem.is_none() {
        0
    } else {
        before.saturating_add(1)
    }
}

/// The first look comes a moment after the first picture.
fn is_missing_in(without_secs: u32, secs: u32) -> bool {
    without_secs > 0 && without_secs + 3 >= secs
}

fn after_without(track_name: &str) -> &str {
    match track_name {
        "Game" => "the game's sound",
        "Voice" => "voice chat",
        "Microphone" => "your voice",
        _ => "music and browser",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Which tracks are opened anew when `change` is made in the settings.
    fn opened_anew(change: impl FnOnce(&mut AudioConfig)) -> Vec<&'static str> {
        let before = AudioConfig { capture_other_desktop_track: true, ..AudioConfig::default() };
        let mut after = before.clone();
        change(&mut after);
        let open = tracks_of(&before);
        tracks_of(&after)
            .iter()
            .filter(|settings| !open.contains(settings))
            .map(|s| match () {
                _ if s.capture_game_track => "game",
                _ if s.capture_voice_track => "voice",
                _ if s.capture_mic_track => "microphone",
                _ => "other",
            })
            .collect()
    }

    #[test]
    fn a_change_of_one_track_leaves_the_others_alone() {
        assert_eq!(opened_anew(|cfg| cfg.mic_device_id = Some("{2}".into())), ["microphone"]);
        assert_eq!(
            opened_anew(|cfg| cfg.voice_app_executables.push("Mumble.exe".into())),
            ["voice", "other"]
        );
        assert!(opened_anew(|cfg| cfg.capture_mic_track = false).is_empty());
        assert!(opened_anew(|cfg| {
            cfg.auto_highlight_audio_spikes = false;
            cfg.spike_threshold_db = -18.0;
        })
        .is_empty());
        // 256 has always been recorded as 192: there is nothing to change.
        assert!(opened_anew(|cfg| cfg.aac_bitrate_kbps = 256).is_empty());
        assert_eq!(opened_anew(|cfg| cfg.aac_bitrate_kbps = 96).len(), 4);
    }

    #[test]
    fn beside_a_private_window_only_the_game_is_heard() {
        let lane = |name: &str, problem: Option<&str>| LaneStatus {
            name: name.into(),
            recording: true,
            problem: problem.map(Into::into),
            ..Default::default()
        };
        assert!(is_the_game_alone(7, &lane("Game", None)));
        assert!(!is_the_game_alone(0, &lane("Game", None)), "without a game it is the whole PC");
        let too_much = lane("Game", Some("The game's sound cannot be recorded by itself."));
        assert!(!is_the_game_alone(7, &too_much));
        for other in ["Voice", "Microphone", "Other"] {
            assert!(!is_the_game_alone(7, &lane(other, None)));
        }
    }

    #[test]
    fn only_a_track_that_never_had_a_source_is_missing_in_a_clip() {
        let lane = |recording, problem: Option<&str>| LaneStatus {
            recording,
            problem: problem.map(Into::into),
            ..Default::default()
        };
        let unplugged = lane(false, Some("No microphone is connected."));
        let without = (0..40).fold(0, |secs, _| without_secs(secs, &unplugged));
        assert_eq!(without, 40);
        assert!(is_missing_in(without, 30) && is_missing_in(without, 42));
        assert!(!is_missing_in(without, 120), "it was there before");
        // Another microphone is one too, and a voice chat nobody is in is no fault.
        assert_eq!(without_secs(40, &lane(true, Some("Another one is used."))), 0);
        assert_eq!(without_secs(40, &lane(false, None)), 0);
        assert!(!is_missing_in(0, 2));
    }
}
