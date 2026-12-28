//! What is being recorded, from its first picture until it is over: a game, or the screen.
//! And which settings have to wait until then.

use super::lookout::Game;
use super::*;
use lumaclip_core::{EncoderMode, QualityTier};

/// Shorter breaks stay in a clip as they are.
const BREAK_AFTER: chrono::Duration = chrono::Duration::seconds(2);
/// Nobody reads more of them.
const MOST_GAPS: usize = 200;

#[derive(Debug, Clone)]
pub(super) enum Subject {
    Game(Arc<Game>),
    /// The whole screen, for who wants that when no game runs.
    Desktop,
    /// The whole screen, on the page of the first start: see
    /// [`RecorderHandle::trial_recording`].
    Trial,
}

impl Subject {
    pub(super) fn game(&self) -> Option<&Game> {
        match self {
            Self::Game(game) => Some(game),
            Self::Desktop | Self::Trial => None,
        }
    }

    pub(super) fn name(&self) -> &str {
        self.game().map_or("Desktop", |game| &game.name)
    }

    pub(super) fn exe(&self) -> &str {
        self.game().map_or("explorer.exe", |game| &game.exe)
    }

    /// Whether this is the same all the time, without having been closed in between.
    pub(super) fn is_still(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Game(a), Self::Game(b)) => a.pid == b.pid,
            (Self::Desktop, Self::Desktop) | (Self::Trial, Self::Trial) => true,
            _ => false,
        }
    }

    /// Whether this is the same game, maybe started again.
    fn is_the_same_game(&self, other: &Self) -> bool {
        let (Some(a), Some(b)) = (self.game(), other.game()) else { return false };
        // Every program that Windows does not let LumaClip look at has the same name.
        let is_known = !a.exe.eq_ignore_ascii_case(UNKNOWN_EXE_NAME);
        a.pid == b.pid || (a.exe.eq_ignore_ascii_case(&b.exe) && (is_known || a.name == b.name))
    }
}

pub(super) struct Session {
    pub(super) subject: Subject,
    /// When the first picture was recorded.
    began: Option<DateTime<Utc>>,
    /// The times of which there are no pictures, oldest first.
    gaps: Vec<SessionGap>,
    /// Since when there are none now, and why.
    broken_off: Option<(DateTime<Utc>, String)>,
}

impl Session {
    pub(super) fn new(subject: Subject) -> Self {
        Self { subject, began: None, gaps: Vec::new(), broken_off: None }
    }

    /// Whether the game that was closed is here again, so that its recording goes on.
    pub(super) fn goes_on_with(&self, subject: &Subject) -> bool {
        self.subject.is_the_same_game(subject)
    }

    /// No more pictures since `from`. The first reason counts: a game that is closed while
    /// recording is paused leaves one break and not two.
    pub(super) fn breaks_off(&mut self, from: DateTime<Utc>, why: impl Into<String>) {
        if self.began.is_some() && self.broken_off.is_none() {
            self.broken_off = Some((from, why.into()));
        }
    }

    /// There is a picture.
    pub(super) fn goes_on(&mut self) {
        if self.began.is_some() && self.broken_off.is_none() {
            return;
        }
        let to = Utc::now();
        self.began.get_or_insert(to);
        if let Some((from, reason)) = self.broken_off.take() {
            if to - from > BREAK_AFTER {
                if self.gaps.len() == MOST_GAPS {
                    self.gaps.remove(0);
                }
                self.gaps.push(SessionGap { from, to, reason });
            }
        }
    }

    pub(super) fn is_trial(&self) -> bool {
        matches!(self.subject, Subject::Trial)
    }

    /// What is told about its footage when it is saved. `silent`: see [`Footage::silent`].
    pub(super) fn footage(&self, silent: Vec<String>) -> Footage {
        Footage {
            game_name: self.subject.name().into(),
            game_exe: self.subject.exe().into(),
            gaps: self.gaps.clone(),
            silent,
            began: self.began,
            trial: self.is_trial(),
            outcome: Arc::default(),
        }
    }
}

/// Why nothing is recorded although there is something to record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pause {
    ByHand,
    /// "Off until the next game". With the process of the game it began in, 0 for none.
    UntilNextGame(u32),
}

impl Pause {
    /// Another game, or the same one started again, ends the second kind.
    pub(super) fn is_over(self, game: Option<&Game>) -> bool {
        match self {
            Self::ByHand => false,
            Self::UntilNextGame(pid) => game.is_some_and(|game| game.pid != pid),
        }
    }

    /// Once the game it began in is gone, the recorder only waits for the next one.
    pub(super) fn is_told(self, game: Option<&Game>) -> bool {
        self == Self::ByHand || game.is_some()
    }
}

/// The settings that would empty the replay or cut a clip in two. The window has the same
/// list: `waitsForNextGame`.
#[derive(PartialEq)]
struct Waiting<'a> {
    storage_mode: RingStorageMode,
    replay_secs: u32,
    ring_dir: &'a Option<PathBuf>,
    resolution: ResolutionPreset,
    fps: u32,
    codec: lumaclip_core::VideoCodec,
    quality: QualityTier,
    own_quality: Option<(u8, u32)>,
    encoder_mode: EncoderMode,
    zero_cuda_contention: bool,
    split_frame: bool,
    ten_bit_sdr: bool,
}

impl<'a> Waiting<'a> {
    fn of(AppConfig { buffer, video, .. }: &'a AppConfig) -> Self {
        Self {
            storage_mode: buffer.storage_mode,
            replay_secs: buffer.replay_duration_secs,
            ring_dir: &buffer.ring_dir,
            resolution: video.resolution,
            fps: video.fps,
            codec: video.codec,
            quality: video.quality_tier,
            own_quality: (video.quality_tier == QualityTier::Custom)
                .then_some((video.custom_cq, video.custom_max_bitrate_mbps)),
            encoder_mode: video.encoder_mode,
            zero_cuda_contention: video.zero_cuda_contention,
            split_frame: video.dual_nvenc_split_frame,
            ten_bit_sdr: video.ten_bit_sdr,
        }
    }
}

/// Whether something in `wanted` has to wait for the next game.
pub(super) fn waits_for_next_game(in_use: &AppConfig, wanted: &AppConfig) -> bool {
    Waiting::of(in_use) != Waiting::of(wanted)
}

/// `wanted`, but with what has to wait as it is `in_use`.
pub(super) fn usable_now(in_use: &AppConfig, wanted: &AppConfig) -> AppConfig {
    let mut now = wanted.clone();
    let (buffer, video) = (&mut now.buffer, &mut now.video);
    buffer.storage_mode = in_use.buffer.storage_mode;
    buffer.replay_duration_secs = in_use.buffer.replay_duration_secs;
    buffer.ring_dir.clone_from(&in_use.buffer.ring_dir);
    video.resolution = in_use.video.resolution;
    video.fps = in_use.video.fps;
    video.codec = in_use.video.codec;
    video.quality_tier = in_use.video.quality_tier;
    video.custom_cq = in_use.video.custom_cq;
    video.custom_max_bitrate_mbps = in_use.video.custom_max_bitrate_mbps;
    video.encoder_mode = in_use.video.encoder_mode;
    video.zero_cuda_contention = in_use.video.zero_cuda_contention;
    video.dual_nvenc_split_frame = in_use.video.dual_nvenc_split_frame;
    video.ten_bit_sdr = in_use.video.ten_bit_sdr;
    now
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(pid: u32, name: &str, exe: &str) -> Subject {
        Subject::Game(Arc::new(Game {
            hwnd_raw: 1,
            pid,
            name: name.into(),
            exe: exe.into(),
            path: None,
        }))
    }

    #[test]
    fn a_break_is_told_with_its_first_reason() {
        let mut session = Session::new(game(7, "Hades II", "hades2.exe"));
        let ago = |secs| Utc::now() - chrono::Duration::seconds(secs);
        // Before the first picture there is nothing that could break off.
        session.breaks_off(ago(90), "Paused");
        session.goes_on();
        assert!(session.footage(Vec::new()).began.is_some());

        session.breaks_off(ago(60), "Paused");
        session.breaks_off(ago(20), "The game was closed");
        session.goes_on();
        session.breaks_off(ago(1), "1Password was on screen");
        session.goes_on();
        let footage = session.footage(vec!["your voice".into()]);
        let reasons: Vec<&str> = footage.gaps.iter().map(|gap| gap.reason.as_str()).collect();
        assert_eq!(reasons, ["Paused"], "a second is no break");
        let lasted = footage.gaps[0].to - footage.gaps[0].from;
        assert!((60..63).contains(&lasted.num_seconds()));
        assert_eq!((footage.game_name.as_str(), footage.silent.len()), ("Hades II", 1));
    }

    #[test]
    fn a_game_that_is_started_again_goes_on_where_it_was() {
        let closed = Session::new(game(7, "Hades II", "Hades2.exe"));
        assert!(closed.goes_on_with(&game(8, "Hades II", "hades2.exe")));
        assert!(!closed.goes_on_with(&game(8, "Nightline GT", "ngt.exe")));
        assert!(!closed.goes_on_with(&Subject::Desktop));
        // Two games that hide their program are not the same game.
        let hidden = Session::new(game(7, "Valorant", UNKNOWN_EXE_NAME));
        assert!(hidden.goes_on_with(&game(8, "Valorant", UNKNOWN_EXE_NAME)));
        assert!(!hidden.goes_on_with(&game(8, "Fortnite", UNKNOWN_EXE_NAME)));
        // The screen never goes on: what was on it before is something else.
        assert!(!Session::new(Subject::Desktop).goes_on_with(&Subject::Desktop));
    }

    #[test]
    fn off_until_the_next_game_ends_with_it() {
        let (this, next) = (game(7, "A", "a.exe"), game(8, "A", "a.exe"));
        let pause = Pause::UntilNextGame(7);
        assert!(!pause.is_over(this.game()) && pause.is_told(this.game()));
        assert!(!pause.is_over(None) && !pause.is_told(None));
        assert!(pause.is_over(next.game()), "the same game, started again");
        assert!(Pause::UntilNextGame(0).is_over(this.game()));
        assert!(!Pause::ByHand.is_over(next.game()) && Pause::ByHand.is_told(None));
    }

    type Change = fn(&mut AppConfig);

    #[test]
    fn what_would_empty_the_replay_waits_for_the_next_game() {
        let changes: [Change; 12] = [
            |c| c.buffer.storage_mode = RingStorageMode::RamOnly,
            |c| c.buffer.replay_duration_secs = 300,
            |c| c.buffer.ring_dir = Some("F:\\Replay".into()),
            |c| c.video.resolution = ResolutionPreset::P1080,
            |c| c.video.fps = 120,
            |c| c.video.codec = lumaclip_core::VideoCodec::Hevc10Bit,
            |c| c.video.quality_tier = QualityTier::Maximum,
            |c| (c.video.quality_tier, c.video.custom_cq) = (QualityTier::Custom, 20),
            |c| c.video.encoder_mode = EncoderMode::Quality,
            |c| c.video.zero_cuda_contention ^= true,
            |c| c.video.dual_nvenc_split_frame ^= true,
            |c| c.video.ten_bit_sdr ^= true,
        ];
        let in_use = AppConfig::default_with_clips_dir("C:\\Clips".into());
        for (n, change) in changes.iter().enumerate() {
            let mut wanted = in_use.clone();
            change(&mut wanted);
            wanted.audio.capture_mic_track = false;
            assert!(waits_for_next_game(&in_use, &wanted), "change {n}");
            let now = usable_now(&in_use, &wanted);
            assert!(!waits_for_next_game(&in_use, &now), "change {n}");
            assert!(!now.audio.capture_mic_track, "the rest does not wait for it");
        }
    }

    #[test]
    fn everything_else_works_at_once() {
        let changes: [Change; 15] = [
            |c| c.hotkeys.save_replay = "Alt+F1".into(),
            |c| c.sounds.volume = 0,
            |c| c.audio.mic_device_id = Some("{2}".into()),
            |c| c.audio.capture_voice_track = false,
            |c| c.audio.aac_bitrate_kbps = 96,
            |c| c.audio.spike_threshold_db = -18.0,
            |c| c.video.capture_cursor = true,
            |c| c.video.monitor_id = Some("2".into()),
            |c| c.video.capture_mode = CaptureMode::DxgiMonitor,
            |c| c.video.always_the_window = true,
            |c| c.video.allow_desktop_recording = true,
            |c| c.video.ignored_game_executables.push("a.exe".into()),
            |c| c.privacy.enabled = false,
            |c| c.buffer.max_unstarred_storage_gb = 5,
            // Counts only with the quality "Custom".
            |c| c.video.custom_cq = 20,
        ];
        let in_use = AppConfig::default_with_clips_dir("C:\\Clips".into());
        for (n, change) in changes.iter().enumerate() {
            let mut wanted = in_use.clone();
            change(&mut wanted);
            assert!(!waits_for_next_game(&in_use, &wanted), "change {n}");
        }
    }
}
