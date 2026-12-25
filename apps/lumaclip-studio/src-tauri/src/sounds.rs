//! The three sounds of a save: a low note when the key is pressed, a higher one when the
//! clip is safe, two knocks when there was nothing to save. The player hears how it went
//! without looking away from the game.

use crate::commands::shell::SoundKind;
use lumaclip_core::SoundConfig;
use lumaclip_daemon::DaemonUiEvent;
use parking_lot::Mutex;
use std::f32::consts::TAU;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
};

const SAMPLE_RATE: u32 = 48_000;

/// Plays a sound without waiting for it, whatever the settings say. `volume`: 0 to 100.
pub(crate) fn play(kind: SoundKind, volume: u8) {
    static PLAYER: OnceLock<SyncSender<(SoundKind, u8)>> = OnceLock::new();
    if volume == 0 {
        return;
    }
    let player = PLAYER.get_or_init(|| {
        let (tx, rx) = sync_channel(4);
        let _ = std::thread::Builder::new()
            .name("lumaclip-sounds".into())
            .spawn(move || play_what_comes(rx));
        tx
    });
    // Four are waiting already: one more would come too late to mean anything.
    let _ = player.try_send((kind, volume));
}

fn play_as_set(kind: SoundKind, settings: &SoundConfig) {
    if settings.enabled {
        play(kind, settings.volume);
    }
}

/// A key has arrived. Heard at once, whatever comes of it.
pub(crate) fn key_pressed(heard: bool, settings: &SoundConfig) {
    ANSWERS.lock().owed = Some(Instant::now());
    if heard {
        play_as_set(SoundKind::Pressed, settings);
    }
}

/// Plays what an event of the recorder calls for.
pub(crate) fn answer(event: &DaemonUiEvent, settings: &SoundConfig) {
    let sound = ANSWERS.lock().sound_for(event, Instant::now());
    if let Some(kind) = sound {
        play_as_set(kind, settings);
    }
}

static ANSWERS: Mutex<Answers> = Mutex::new(Answers { owed: None, knocked: None });

struct Answers {
    /// When the last key was pressed that nothing has answered yet.
    owed: Option<Instant>,
    knocked: Option<Instant>,
}

/// An error this long after a key is about something else.
const ANSWERS_WITHIN: Duration = Duration::from_secs(5);
/// One failed save is reported by up to three events in a row; it knocks once.
const SAME_FAILURE: Duration = Duration::from_millis(1500);

impl Answers {
    fn sound_for(&mut self, event: &DaemonUiEvent, now: Instant) -> Option<SoundKind> {
        let since = |at: Option<Instant>| at.map(|at| now.saturating_duration_since(at));
        let failed = match event {
            DaemonUiEvent::ReplaySaved { .. } | DaemonUiEvent::ScreenshotSaved { .. } => {
                self.owed = None;
                return Some(SoundKind::Saved);
            }
            DaemonUiEvent::MarkerDropped { .. } | DaemonUiEvent::ManualRecordToggled { .. } => {
                self.owed = None;
                false
            }
            DaemonUiEvent::NothingToSave { .. } | DaemonUiEvent::SaveEnded { clip_id: None, .. } => true,
            DaemonUiEvent::PipelineError { .. } => since(self.owed).is_some_and(|d| d < ANSWERS_WITHIN),
            _ => false,
        };
        if !failed || since(self.knocked).is_some_and(|d| d < SAME_FAILURE) {
            return None;
        }
        self.owed = None;
        self.knocked = Some(now);
        Some(SoundKind::Nothing)
    }
}

/// How loud a sound is at this volume. 60 is comfortable beside a game; 100 still leaves
/// half of what the samples can hold. Squared, because that is how loudness is heard.
fn gain(volume: u8) -> f32 {
    0.16 * (volume.min(100) as f32 / 60.0).powi(2)
}

/// The sounds at full level, 48 kHz mono, made the first time one is needed.
fn wave(kind: SoundKind) -> &'static [f32] {
    static WAVES: OnceLock<[Vec<f32>; 3]> = OnceLock::new();
    let waves = WAVES.get_or_init(|| {
        [
            notes(&[(587.33, 0.0, 0.13)]),
            notes(&[(880.0, 0.0, 0.26)]),
            notes(&[(233.08, 0.0, 0.12), (233.08, 0.17, 0.2)]),
        ]
    });
    match kind {
        SoundKind::Pressed => &waves[0],
        SoundKind::Saved => &waves[1],
        SoundKind::Nothing => &waves[2],
    }
}

/// Notes given as pitch, start and length in seconds. Each rises for 5 ms and then dies
/// away; the octave above it makes it carry on small speakers.
fn notes(notes: &[(f32, f32, f32)]) -> Vec<f32> {
    const RISE: f32 = 0.005;
    /// What is left of a note at its end: 52 dB less, which is silence here.
    const LEFT: f32 = 0.0025;
    let at = |secs: f32| (secs * SAMPLE_RATE as f32).round() as usize;
    let end = notes.iter().map(|&(_, start, length)| at(start + length)).max().unwrap_or(0);
    let mut wave = vec![0.0f32; end];
    for &(pitch, start, length) in notes {
        for (i, sample) in wave[at(start)..at(start + length)].iter_mut().enumerate() {
            let t = i as f32 / SAMPLE_RATE as f32;
            let level = (t / RISE).min(1.0) * LEFT.powf((t - RISE).max(0.0) / (length - RISE));
            *sample += level * ((TAU * pitch * t).sin() + 0.18 * (TAU * 2.0 * pitch * t).sin());
        }
    }
    wave
}

/// Sleeps until there is something to play. The sound device is open only while it plays.
fn play_what_comes(sounds: Receiver<(SoundKind, u8)>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    while let Ok(first) = sounds.recv() {
        if let Err(e) = play_from(first, &sounds) {
            // No device, or a game has it for itself. The balloon and the light remain.
            tracing::debug!("A sound was not played: {e}");
        }
    }
}

/// Plays one sound, and those that arrive meanwhile right after it.
fn play_from(first: (SoundKind, u8), more: &Receiver<(SoundKind, u8)>) -> windows::core::Result<()> {
    /// In units of 100 ns. Longer than any of the sounds, so that each fits in as a whole.
    const HALF_A_SECOND: i64 = 5_000_000;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: 1,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * 4,
        nBlockAlign: 4,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let speaker = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = speaker.Activate(CLSCTX_ALL, None)?;
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            HALF_A_SECOND,
            0,
            &format,
            None,
        )?;
        let room = client.GetBufferSize()? as usize;
        let out: IAudioRenderClient = client.GetService()?;

        let mut next = Some(first);
        let mut started = false;
        while let Some((kind, volume)) = next {
            let wave = wave(kind);
            let wave = &wave[..wave.len().min(room)];
            let buffer = out.GetBuffer(wave.len() as u32)? as *mut f32;
            for (i, sample) in wave.iter().enumerate() {
                buffer.add(i).write(sample * gain(volume));
            }
            out.ReleaseBuffer(wave.len() as u32, 0)?;
            if !started {
                client.Start()?;
                started = true;
            }
            std::thread::sleep(Duration::from_secs_f32(wave.len() as f32 / SAMPLE_RATE as f32));
            // Windows takes the samples in its own time. A device that stopped taking them
            // must not keep this thread.
            for _ in 0..100 {
                if client.GetCurrentPadding()? == 0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            next = more.try_recv().ok();
        }
        // The last samples are on their way to the speaker.
        std::thread::sleep(Duration::from_millis(30));
        client.Stop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY_KIND: [SoundKind; 3] = [SoundKind::Pressed, SoundKind::Saved, SoundKind::Nothing];

    fn loudest(wave: &[f32]) -> f32 {
        wave.iter().fold(0.0, |max, s| max.max(s.abs()))
    }

    /// How strong a pitch is in a stretch of sound: 1 for a note of level 1 all through.
    fn strength(wave: &[f32], pitch: f32) -> f32 {
        let (mut a, mut b) = (0.0f32, 0.0f32);
        for (i, s) in wave.iter().enumerate() {
            let angle = TAU * pitch * i as f32 / SAMPLE_RATE as f32;
            a += s * angle.sin();
            b += s * angle.cos();
        }
        2.0 * a.hypot(b) / wave.len() as f32
    }

    fn ms(ms: usize) -> usize {
        ms * SAMPLE_RATE as usize / 1000
    }

    #[test]
    fn each_sound_has_its_pitch_and_length() {
        for (kind, pitch, length) in [
            (SoundKind::Pressed, 587.33, 130),
            (SoundKind::Saved, 880.0, 260),
            (SoundKind::Nothing, 233.08, 370),
        ] {
            let wave = wave(kind);
            assert_eq!(wave.len(), ms(length), "{kind:?}");
            let wave = &wave[..ms(120)];
            let own = strength(wave, pitch);
            for other in [233.08, 587.33, 880.0] {
                if other != pitch {
                    assert!(own > 5.0 * strength(wave, other), "{kind:?} also sounds at {other}");
                }
            }
            let octave = strength(wave, 2.0 * pitch) / own;
            assert!((0.12..0.24).contains(&octave), "{kind:?}: the octave is at {octave}");
        }
    }

    #[test]
    fn nothing_to_save_is_two_knocks_with_silence_between() {
        let wave = wave(SoundKind::Nothing);
        assert!(loudest(&wave[..ms(60)]) > 0.8);
        assert!(loudest(&wave[ms(121)..ms(169)]) == 0.0);
        assert!(loudest(&wave[ms(170)..ms(230)]) > 0.8);
    }

    /// A jump in the wave is a click in the speaker.
    #[test]
    fn a_sound_rises_quickly_and_ends_in_silence() {
        for kind in EVERY_KIND {
            let wave = wave(kind);
            assert_eq!(wave[0], 0.0, "{kind:?}");
            assert!(loudest(&wave[..ms(10)]) > 0.5, "{kind:?} is late");
            assert!(loudest(&wave[wave.len() - ms(3)..]) < 0.01, "{kind:?} is cut off");
        }
    }

    #[test]
    fn the_volume_never_clips_and_sixty_is_comfortable() {
        for kind in EVERY_KIND {
            assert!(loudest(wave(kind)) * gain(100) < 0.6);
            assert!(loudest(wave(kind)) * gain(255) < 0.6, "a volume out of range");
            assert!((0.1..0.2).contains(&(loudest(wave(kind)) * gain(60))));
        }
        assert!((0..100).all(|v| gain(v) < gain(v + 1)));
        assert_eq!(gain(0), 0.0);
    }

    fn saved() -> DaemonUiEvent {
        DaemonUiEvent::ReplaySaved {
            clip_id: "c".into(),
            file_path: String::new(),
            game_name: String::new(),
            duration_ms: 1,
            notes: Vec::new(),
            trial: false,
        }
    }

    fn ended(clip_id: Option<&str>) -> DaemonUiEvent {
        DaemonUiEvent::SaveEnded { save_id: "s".into(), clip_id: clip_id.map(str::to_string) }
    }

    fn error() -> DaemonUiEvent {
        DaemonUiEvent::PipelineError { message: String::new() }
    }

    #[test]
    fn a_saved_clip_is_heard_when_it_is_safe() {
        let mut answers = Answers { owed: None, knocked: None };
        let now = Instant::now();
        let start = DaemonUiEvent::SaveStarted {
            save_id: "s".into(),
            kind: lumaclip_core::SaveKind::Replay,
            game_name: String::new(),
        };
        assert_eq!(answers.sound_for(&start, now), None);
        assert_eq!(answers.sound_for(&ended(Some("c")), now), None);
        assert_eq!(answers.sound_for(&saved(), now), Some(SoundKind::Saved));
    }

    #[test]
    fn a_failed_save_knocks_once_however_many_events_report_it() {
        let mut answers = Answers { owed: Some(Instant::now()), knocked: None };
        let now = Instant::now();
        assert_eq!(answers.sound_for(&ended(None), now), Some(SoundKind::Nothing));
        assert_eq!(answers.sound_for(&error(), now), None);
        let nothing = DaemonUiEvent::NothingToSave { message: String::new() };
        assert_eq!(answers.sound_for(&nothing, now + Duration::from_millis(200)), None);
        assert_eq!(
            answers.sound_for(&nothing, now + Duration::from_secs(2)),
            Some(SoundKind::Nothing),
            "the next key press gets its own answer"
        );
    }

    #[test]
    fn an_error_knocks_only_when_it_answers_a_key() {
        let mut answers = Answers { owed: None, knocked: None };
        let now = Instant::now();
        assert_eq!(answers.sound_for(&error(), now), None, "nobody pressed anything");
        answers.owed = Some(now);
        assert_eq!(answers.sound_for(&error(), now + Duration::from_secs(20)), None);
        answers.owed = Some(now);
        let marked = DaemonUiEvent::MarkerDropped { label: String::new() };
        assert_eq!(answers.sound_for(&marked, now), None);
        assert_eq!(answers.sound_for(&error(), now), None, "the key was answered before");
        answers.owed = Some(now);
        assert_eq!(answers.sound_for(&error(), now), Some(SoundKind::Nothing));
    }
}
