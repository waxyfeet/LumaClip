//! The sound lanes. Each track of a recording has one: a thread that opens what the track
//! listens to, puts what it hears on the time line ([`crate::timeline`]) and sends it as AAC.

use crate::mf_aac::{ComInitGuard, MfAacEncoder};
use crate::process_tree::{resolve_root_pid, running_programs};
use crate::timeline::{frame_times_us, sample_at, stretch, Mix, SourceClock, HOLD};
use crate::wasapi::{Device, EndpointWatch, Stream};
use anyhow::Result;
use crossbeam_channel::{Sender, TrySendError};
use lumaclip_capture::qpc_now_us;
use lumaclip_core::AudioConfig;
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{E_ACCESSDENIED, HANDLE};
use windows::Win32::Media::Audio::AUDCLNT_E_DEVICE_IN_USE;
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};

/// How often a lane takes the sound of a program. Windows keeps only 30 ms of it.
const PROGRAM_TURN: Duration = Duration::from_millis(10);
/// How often a lane takes the sound of a device. Windows keeps a second of that, so a late
/// round loses nothing.
const DEVICE_TURN: Duration = Duration::from_millis(20);
/// The same for a lane that listens to nothing, which only fills its track with silence.
const IDLE_TURN: Duration = Duration::from_millis(100);
/// How often a lane checks that it listens to the right things.
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// How often the running programs are searched for voice programs.
const LOOK_FOR_VOICE_EVERY: Duration = Duration::from_secs(3);
/// A program whose sound Windows did not hand out is not asked again for this long. An
/// attempt can take 3 s, in which the lane takes no sound from the others.
const REFUSED_FOR: Duration = Duration::from_secs(30);
/// So many voice programs are recorded at the same time.
const MAX_VOICE_PROGRAMS: usize = 4;
/// A lane that slept longer than this between two rounds did so because the PC did.
const PC_SLEPT: Duration = Duration::from_secs(2);
/// How long the game's own sound has to be recorded before that counts as working.
const GAME_ALONE_WORKED_AFTER: Duration = Duration::from_secs(30);
/// Sound below this is not heard.
const QUIET_DB: f32 = -50.0;

#[derive(Debug, Clone)]
pub struct EncodedAudioPacket {
    pub track_index: u8,
    pub track_name: Arc<str>,
    pub data: Vec<u8>,
    pub pts_us: i64,
    pub duration_us: i64,
    pub rms_db: f32,
}

/// What a sound lane is doing, for the light and for "what a save would hold".
#[derive(Debug, Clone, Default)]
pub struct LaneStatus {
    /// "Game", "Voice", "Microphone", "Other": the names the tracks have in a clip.
    pub name: String,
    /// What it listens to: "Headset (Realtek)", "Discord, TeamSpeak", "the whole PC".
    pub source: Option<String>,
    /// Sound from its source reaches the recording.
    pub recording: bool,
    /// Why it does not, or not as asked for ("Headset cannot be opened."), in words for the
    /// user. A voice lane with no voice program running has no problem.
    pub problem: Option<String>,
    /// Loudest recent value in dB; -96 is silence.
    pub peak_db: f32,
}

/// The number each kind of track has in every packet it sends, whether or not the other
/// tracks are recorded. The numbers used to be handed out in order to the tracks that were
/// switched on, so switching one off in Settings renumbered the ones after it: a replay
/// that spanned the change continued "Voice" with the microphone's audio. (The MP4 writer
/// groups packets by this number and numbers the tracks of the file itself.)
const GAME_TRACK_ID: u8 = 0;
const VOICE_TRACK_ID: u8 = 1;
const MICROPHONE_TRACK_ID: u8 = 2;
const OTHER_TRACK_ID: u8 = 3;

/// The tracks `cfg` asks for: number and name, in the order they are shown.
fn planned_audio_tracks(cfg: &AudioConfig) -> Vec<(u8, &'static str)> {
    [
        (cfg.capture_game_track, GAME_TRACK_ID, "Game"),
        (cfg.capture_voice_track, VOICE_TRACK_ID, "Voice"),
        (cfg.capture_mic_track, MICROPHONE_TRACK_ID, "Microphone"),
        (cfg.capture_other_desktop_track, OTHER_TRACK_ID, "Other"),
    ]
    .into_iter()
    .filter_map(|(on, id, name)| on.then_some((id, name)))
    .collect()
}

/// Runs the lanes of all tracks that are switched on (Game, Voice, Microphone, Other). They
/// start to record right away and end when this is dropped.
///
/// Starting and dropping it wait for the threads. The other functions only leave a note for
/// the lanes or read one, so the thread that records the picture may call them.
pub struct AudioCaptureManager {
    control: Arc<Control>,
    shown: Vec<Arc<Shown>>,
    handles: Vec<JoinHandle<()>>,
    track_names: Vec<String>,
}

impl AudioCaptureManager {
    pub fn start(cfg: &AudioConfig, tx: Sender<EncodedAudioPacket>) -> Result<Self> {
        let control = Arc::new(Control::default());
        let voice = Arc::new(VoicePrograms::new(cfg.voice_app_executables.clone()));
        let mut manager = Self {
            control,
            shown: Vec::new(),
            handles: Vec::new(),
            track_names: Vec::new(),
        };
        for (id, name) in planned_audio_tracks(cfg) {
            let kind = match id {
                GAME_TRACK_ID => LaneKind::Game,
                VOICE_TRACK_ID => LaneKind::Voice,
                MICROPHONE_TRACK_ID => LaneKind::Microphone(
                    cfg.mic_device_id
                        .as_deref()
                        .map(|id| id.trim().to_string())
                        .filter(|id| !id.is_empty()),
                ),
                _ => LaneKind::Other,
            };
            let shown = Arc::new(Shown::new(name));
            manager.shown.push(shown.clone());
            let (control, voice) = (manager.control.clone(), voice.clone());
            let (kbps, tx) = (cfg.track_kbps(), tx.clone());
            let handle = thread::Builder::new()
                .name(format!("lumaclip-audio-{id}-{name}"))
                .spawn(move || run_lane(kind, voice, Output::new(id, name, kbps, shown, tx), &control))
                .expect("failed to spawn audio capture thread");
            manager.handles.push(handle);
            manager.track_names.push(name.to_string());
        }
        Ok(manager)
    }

    /// The game the Game track listens to, 0 for none. Any process of the game will do.
    pub fn set_active_game_pid(&self, pid: u32) {
        self.control.change(|wanted| wanted.game_pid = pid);
    }

    pub fn track_names(&self) -> &[String] {
        &self.track_names
    }

    /// What every lane is doing right now, in the order of [`Self::track_names`].
    pub fn lanes(&self) -> Vec<LaneStatus> {
        self.shown.iter().map(|shown| shown.status()).collect()
    }

    /// `false` while nothing is recorded (paused, hidden, no game): the lanes let go of the
    /// microphone and of the programs they listen to, and take them again on `true`.
    pub fn set_capturing(&self, capturing: bool) {
        self.control.change(|wanted| wanted.capturing = capturing);
    }

    /// Returns the smoothed live peak audio level in dBFS (`-96.0..=0.0`) across all active tracks.
    pub fn active_peak_db(&self) -> f32 {
        self.shown
            .iter()
            .map(|shown| shown.peak_db())
            .fold(-96.0_f32, f32::max)
    }
}

impl Drop for AudioCaptureManager {
    fn drop(&mut self) {
        self.control.change(|wanted| wanted.stop = true);
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

/// What the recorder wants from the lanes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wanted {
    capturing: bool,
    game_pid: u32,
    stop: bool,
}

/// The note with what is wanted, and the bell that wakes the lanes when it changes.
struct Control {
    wanted: Mutex<Wanted>,
    changed: Condvar,
}

impl Default for Control {
    fn default() -> Self {
        Self {
            wanted: Mutex::new(Wanted {
                capturing: true,
                game_pid: 0,
                stop: false,
            }),
            changed: Condvar::new(),
        }
    }
}

impl Control {
    fn change(&self, change: impl FnOnce(&mut Wanted)) {
        let mut wanted = self.wanted.lock();
        let before = *wanted;
        change(&mut wanted);
        if *wanted != before {
            self.changed.notify_all();
        }
    }

    fn wanted(&self) -> Wanted {
        *self.wanted.lock()
    }

    /// Sleeps until something else is wanted than `known`, but not longer than `limit`.
    fn wait(&self, known: Wanted, limit: Option<Duration>) -> Wanted {
        let until = limit.map(|limit| Instant::now() + limit);
        let mut wanted = self.wanted.lock();
        while *wanted == known {
            match until {
                Some(until) => {
                    if self.changed.wait_until(&mut wanted, until).timed_out() {
                        break;
                    }
                }
                None => self.changed.wait(&mut wanted),
            }
        }
        *wanted
    }
}

/// What a lane lets the rest of the program see.
struct Shown {
    status: Mutex<LaneStatus>,
    peak_db: AtomicU32,
}

impl Shown {
    fn new(name: &str) -> Self {
        Self {
            status: Mutex::new(LaneStatus {
                name: name.to_string(),
                ..LaneStatus::default()
            }),
            peak_db: AtomicU32::new((-96.0_f32).to_bits()),
        }
    }

    fn peak_db(&self) -> f32 {
        f32::from_bits(self.peak_db.load(Ordering::Relaxed))
    }

    fn status(&self) -> LaneStatus {
        LaneStatus {
            peak_db: self.peak_db(),
            ..self.status.lock().clone()
        }
    }
}

/// The voice programs that run. The lanes that want to know share one look at the processes.
struct VoicePrograms {
    listed: Vec<String>,
    last_look: Mutex<Option<(Instant, Vec<(u32, String)>)>>,
}

impl VoicePrograms {
    fn new(listed: Vec<String>) -> Self {
        Self {
            listed,
            last_look: Mutex::new(None),
        }
    }

    /// Makes the next question a fresh look.
    fn look_again(&self) {
        if let Some((at, _)) = self.last_look.lock().as_mut() {
            *at = at.checked_sub(LOOK_FOR_VOICE_EVERY).unwrap_or(*at);
        }
    }

    /// The root process and the file name of each, in the order of the user's list.
    fn running(&self) -> Vec<(u32, String)> {
        let mut last_look = self.last_look.lock();
        let is_due = match &*last_look {
            Some((at, _)) => at.elapsed() >= LOOK_FOR_VOICE_EVERY,
            None => true,
        };
        if is_due {
            let programs = running_programs(&self.listed).unwrap_or_else(|e| {
                tracing::debug!("The running programs cannot be listed: {e:#}");
                // Better to go on with the ones that ran a moment ago than to let go of them.
                last_look.take().map(|(_, programs)| programs).unwrap_or_default()
            });
            *last_look = Some((Instant::now(), programs));
        }
        last_look.as_ref().map(|(_, programs)| programs.clone()).unwrap_or_default()
    }
}

/// Limits how often the Game track leaves the system-wide fallback to try per-process
/// capture again. The fallback used to be permanent for the rest of the game session, so
/// one failed attempt at launch (when the system is busiest) meant every clip of that
/// session had Discord, music and notifications mixed into the game track.
#[derive(Default)]
struct GameFallbackRetry {
    pid: u32,
    attempts: u32,
}

impl GameFallbackRetry {
    /// How long the fallback stream that is about to start may run before per-process
    /// capture is tried again: 10 s, then 30 s, then 90 s, then `None` (stay on the
    /// fallback; a failed attempt can cost seconds of audio, so it is not repeated forever).
    ///
    /// `retry_failed`: the stream before this one was a fallback that ended because its
    /// wait was over, and per-process capture failed again. Only that moves on to the next,
    /// longer wait. A fallback stream that ended for another reason (the output device
    /// changed, a voice app started) was not such an attempt: it used to count as one, so
    /// plugging in a headset three times left the Game track on the fallback for the rest
    /// of the game.
    fn next_wait(&mut self, game_pid: u32, retry_failed: bool) -> Option<Duration> {
        if self.pid != game_pid {
            self.pid = game_pid;
            self.attempts = 0;
        } else if retry_failed {
            self.attempts += 1;
        }
        (self.attempts < 3).then(|| Duration::from_secs(10 * 3u64.pow(self.attempts)))
    }

    /// Per-process capture of the game ran for a while: the retries made to get there
    /// are not held against a later failure.
    fn capture_worked(&mut self) {
        self.attempts = 0;
    }
}

/// What a lane listens to.
enum LaneKind {
    /// The game and nothing else. With no game, everything that is played.
    Game,
    /// All voice programs that run, added up.
    Voice,
    /// The microphone with this ID, or the one Windows uses.
    Microphone(Option<String>),
    /// Everything but the game. With no game, everything but the voice chat.
    Other,
}

/// One open stream of a lane.
struct Source {
    stream: Stream,
    clock: SourceClock,
    /// "Discord", "Headset (Realtek)", "the whole PC". A name in it is [`named`].
    name: String,
    /// The program that is listened to, or left out. 0 for a device.
    pid: u32,
    /// The game's own sound, not a way around it.
    is_game_alone: bool,
    /// Only a device has one: it tells when another device should be used.
    watch: Option<EndpointWatch>,
    opened_at: Instant,
}

impl Source {
    fn new(stream: Stream, name: impl Into<String>) -> Self {
        Self {
            stream,
            clock: SourceClock::default(),
            name: name.into(),
            pid: 0,
            is_game_alone: false,
            watch: None,
            opened_at: Instant::now(),
        }
    }

    fn is_device(&self) -> bool {
        self.watch.is_some()
    }

    /// Everything that goes to the speakers. An error is a sentence for the user.
    fn whole_pc() -> Result<Self, String> {
        let watch = EndpointWatch::new(false, None);
        let device = Device::default(false)
            .map_err(|_| "No speakers or headphones are connected.".to_string())?;
        let stream =
            Stream::of_device(&device).map_err(|e| cannot_open(&named(&device.name), false, &e))?;
        Ok(Self {
            watch: Some(watch),
            ..Self::new(stream, "the whole PC")
        })
    }
}

struct Lane {
    kind: LaneKind,
    voice: Arc<VoicePrograms>,
    sources: Vec<Source>,
    /// What the user should know about them.
    problem: Option<String>,
    /// When to check next that they are the right ones.
    look_at: Instant,
    game_pid: u32,

    // Only for the Game track, while it cannot have the game's own sound:
    retry: GameFallbackRetry,
    /// When to try again.
    retry_at: Option<Instant>,
    /// That time has come, and it did not work yet.
    is_retry: bool,
    /// The game's own sound broke off soon after it was opened: use the way around it.
    game_alone_broke: bool,

    /// Voice programs whose sound could not be opened, and when.
    refused: Vec<(u32, Instant)>,

    mix: Mix,
    out: Output,
    last_warn: LastWarn,
    /// What one source had to say in this round, and the same stretched.
    run: Vec<i16>,
    stretched: Vec<i16>,
}

fn run_lane(kind: LaneKind, voice: Arc<VoicePrograms>, out: Output, control: &Control) {
    let _com = ComInitGuard::init_multithreaded();
    let _priority = AudioPriority::take();
    let mut lane = Lane::new(kind, voice, out);
    let mut wanted = control.wanted();
    while !wanted.stop && !lane.out.is_closed {
        if !wanted.capturing {
            lane.close();
            wanted = control.wait(wanted, None);
            continue;
        }
        lane.turn(wanted.game_pid);
        let since = Instant::now();
        wanted = lane.rest(control, wanted);
        if since.elapsed() > PC_SLEPT {
            // What the streams still hold is from before the sleep, and their devices may be
            // gone. Open them anew.
            lane.close();
        }
    }
    lane.close();
}

impl Lane {
    fn new(kind: LaneKind, voice: Arc<VoicePrograms>, out: Output) -> Self {
        Self {
            kind,
            voice,
            sources: Vec::new(),
            problem: None,
            look_at: Instant::now(),
            game_pid: 0,
            retry: GameFallbackRetry::default(),
            retry_at: None,
            is_retry: false,
            game_alone_broke: false,
            refused: Vec::new(),
            mix: Mix::starting_at(sample_at(qpc_now_us())),
            out,
            last_warn: None,
            run: Vec::with_capacity(8192),
            stretched: Vec::with_capacity(8192),
        }
    }

    /// One round: listen to the right things, take what they have, hand out what is old enough.
    fn turn(&mut self, game_pid: u32) {
        // What was heard up to here is in the streams, so all of it is in place before the
        // frames of that time are handed out.
        let now = sample_at(qpc_now_us());
        if game_pid != self.game_pid {
            self.game_pid = game_pid;
            if matches!(self.kind, LaneKind::Game | LaneKind::Other) {
                self.sources.clear();
                (self.retry_at, self.is_retry, self.game_alone_broke) = (None, false, false);
                self.look_at = Instant::now();
            }
        }
        if Instant::now() >= self.look_at {
            self.look_at = Instant::now() + LOOK_EVERY;
            self.check_sources();
        }
        self.read_sources();
        let out = &mut self.out;
        self.mix
            .hand_out_until(now - HOLD, &mut |frame, pcm| out.feed(frame, pcm));
    }

    /// Sleeps until the next round is due or, where that is far off, something else is wanted.
    fn rest(&self, control: &Control, known: Wanted) -> Wanted {
        if self.sources.iter().any(|source| !source.is_device()) {
            // Exact to a millisecond. The wait below can take 30 ms when asked for 10.
            thread::sleep(PROGRAM_TURN);
            control.wanted()
        } else if !self.sources.is_empty() {
            control.wait(known, Some(DEVICE_TURN))
        } else {
            control.wait(known, Some(IDLE_TURN))
        }
    }

    /// Lets go of the devices, the programs and the encoder. What was heard so far is sent.
    fn close(&mut self) {
        self.sources.clear();
        self.problem = None;
        self.look_at = Instant::now();
        let out = &mut self.out;
        self.mix
            .hand_out_rest(&mut |frame, pcm| out.feed(frame, pcm));
        self.out.close();
        self.show();
    }

    fn check_sources(&mut self) {
        if matches!(self.kind, LaneKind::Voice) {
            self.follow_voice_programs();
        } else {
            if self.wants_another_source() {
                self.sources.clear();
            }
            if self.sources.is_empty() {
                self.problem = None;
                match self.open_source() {
                    Ok(source) => self.sources.push(source),
                    Err(problem) => self.problem = Some(problem),
                }
            }
        }
        self.show();
    }

    fn wants_another_source(&mut self) -> bool {
        let Some(source) = self.sources.first() else {
            return false;
        };
        if source.watch.as_ref().is_some_and(|w| w.should_reopen()) {
            tracing::info!("Track {}: audio device changed, re-opening", self.out.track_name);
            return true;
        }
        match self.kind {
            LaneKind::Game if source.is_game_alone => {
                if source.opened_at.elapsed() >= GAME_ALONE_WORKED_AFTER {
                    self.retry.capture_worked();
                    self.is_retry = false;
                }
                false
            }
            LaneKind::Game => {
                self.is_retry = self.retry_at.is_some_and(|at| Instant::now() >= at);
                self.is_retry
            }
            LaneKind::Other if self.game_pid == 0 => self.left_out_without_a_game().0 != source.pid,
            _ => false,
        }
    }

    /// Opens what a lane with one source should listen to. An error is a sentence for the user.
    fn open_source(&mut self) -> Result<Source, String> {
        match &self.kind {
            LaneKind::Game if self.game_pid == 0 => Source::whole_pc(),
            LaneKind::Game => self.open_game(),
            LaneKind::Microphone(chosen) => {
                let chosen = chosen.clone();
                self.open_microphone(chosen.as_deref())
            }
            // The Voice track has its own way: `follow_voice_programs`.
            LaneKind::Other | LaneKind::Voice => self.open_other(),
        }
    }

    fn open_game(&mut self) -> Result<Source, String> {
        if !std::mem::take(&mut self.game_alone_broke) {
            match Stream::of_program(resolve_root_pid(self.game_pid), true) {
                Ok(stream) => {
                    return Ok(Source {
                        is_game_alone: true,
                        ..Source::new(stream, "the game")
                    })
                }
                Err(e) => self.warn(format!("the game's own sound cannot be opened: {e:#}")),
            }
        }
        let wait = self
            .retry
            .next_wait(self.game_pid, std::mem::take(&mut self.is_retry));
        self.retry_at = wait.map(|wait| Instant::now() + wait);
        // The next best is everything but the voice chat, and then everything there is: a
        // clip without the game's sound would be worse than one with too much.
        let voice = self.voice.running().into_iter().next();
        let without_voice = voice.and_then(|(pid, exe_name)| {
            let stream = Stream::of_program(pid, false).ok()?;
            let name = format!("everything except {}", named(&program_name(&exe_name)));
            Some(Source {
                pid,
                ..Source::new(stream, name)
            })
        });
        let source = match without_voice {
            Some(source) => source,
            None => Source::whole_pc()?,
        };
        self.problem = Some(game_not_alone(&source.name));
        Ok(source)
    }

    fn open_microphone(&mut self, chosen: Option<&str>) -> Result<Source, String> {
        let watch = EndpointWatch::new(true, chosen);
        let (device, missing) = match chosen.map(Device::microphone) {
            Some(Some((device, true))) => (Some(device), None),
            Some(Some((device, false))) => (Device::default(true).ok(), Some(named(&device.name))),
            Some(None) => (Device::default(true).ok(), Some("The chosen microphone".to_string())),
            None => (Device::default(true).ok(), None),
        };
        let Some(device) = device else {
            return Err(microphone_missing(missing.as_deref(), None));
        };
        let name = named(&device.name);
        let stream = Stream::of_device(&device).map_err(|e| {
            self.warn(format!("{name} cannot be opened: {e:#}"));
            cannot_open(&name, true, &e)
        })?;
        self.problem = missing.map(|missing| microphone_missing(Some(&missing), Some(&name)));
        Ok(Source {
            watch: Some(watch),
            ..Source::new(stream, name)
        })
    }

    fn open_other(&mut self) -> Result<Source, String> {
        if self.game_pid > 0 {
            return match Stream::of_program(resolve_root_pid(self.game_pid), false) {
                Ok(stream) => Ok(Source::new(stream, "everything except the game")),
                Err(e) => {
                    self.warn(format!("the sound of other programs cannot be opened: {e:#}"));
                    self.look_at = Instant::now() + REFUSED_FOR;
                    Err("The sound of other programs cannot be recorded.".to_string())
                }
            };
        }
        let (pid, name) = self.left_out_without_a_game();
        match Stream::of_program(pid, false) {
            Ok(stream) => Ok(Source {
                pid,
                ..Source::new(stream, name)
            }),
            Err(e) => {
                self.warn(format!("{name} cannot be opened: {e:#}"));
                Ok(Source {
                    pid,
                    ..Source::whole_pc()?
                })
            }
        }
    }

    /// What the Other track leaves out while there is no game, and what it then listens to: the
    /// voice chat has a track of its own, and LumaClip's own sounds belong in no clip.
    fn left_out_without_a_game(&self) -> (u32, String) {
        match self.voice.running().into_iter().next() {
            Some((pid, exe_name)) => {
                (pid, format!("everything except {}", named(&program_name(&exe_name))))
            }
            None => (std::process::id(), "the whole PC".to_string()),
        }
    }

    /// Listens to every voice program that runs, and no longer to those that have ended.
    fn follow_voice_programs(&mut self) {
        let mut running = self.voice.running();
        let too_many = running.split_off(running.len().min(MAX_VOICE_PROGRAMS));
        self.sources
            .retain(|source| running.iter().any(|(pid, _)| *pid == source.pid));
        self.refused.retain(|(_, at)| at.elapsed() < REFUSED_FOR);
        let mut refused = Vec::new();
        for (pid, exe_name) in running {
            if self.sources.iter().any(|source| source.pid == pid) {
                continue;
            }
            let name = named(&program_name(&exe_name));
            if !self.refused.iter().any(|(refused, _)| *refused == pid) {
                match Stream::of_program(pid, true) {
                    Ok(stream) => {
                        self.sources.push(Source {
                            pid,
                            ..Source::new(stream, name)
                        });
                        continue;
                    }
                    Err(e) => {
                        self.warn(format!("the sound of {} cannot be opened: {e:#}", named(&exe_name)));
                        self.refused.push((pid, Instant::now()));
                    }
                }
            }
            refused.push(name);
        }
        let too_many: Vec<String> =
            too_many.iter().map(|(_, exe)| named(&program_name(exe))).collect();
        self.problem = voice_problem(&refused, &too_many);
    }

    /// Takes what every source has and puts it in its place.
    fn read_sources(&mut self) {
        let mut i = 0;
        while let Some(source) = self.sources.get_mut(i) {
            self.run.clear();
            let read = source.stream.read(&mut self.run);
            // Taken after the last packet has arrived: no sound can be from later than this.
            let now = sample_at(qpc_now_us());
            if !self.run.is_empty() {
                let quiet = matches!(read, Ok(loudest_db) if loudest_db <= QUIET_DB);
                let place = source.clock.place(self.run.len() / 2, now, quiet);
                let mut run = &self.run[place.skip * 2..];
                if place.stretch != 0 {
                    stretch(run, place.stretch, &mut self.stretched);
                    run = &self.stretched;
                }
                let out = &mut self.out;
                self.mix
                    .add(place.at, run, &mut |frame, pcm| out.feed(frame, pcm));
            }
            match read {
                Ok(_) => i += 1,
                Err(e) => {
                    let source = self.sources.remove(i);
                    self.warn(format!("{} broke off: {e:#}", source.name));
                    self.game_alone_broke = source.is_game_alone
                        && source.opened_at.elapsed() < GAME_ALONE_WORKED_AFTER;
                    // Again at once, unless it had only just been opened. A program may have
                    // ended, so see first what runs.
                    self.look_at = source.opened_at + LOOK_EVERY;
                    self.voice.look_again();
                }
            }
        }
    }

    /// Lets the rest of the program know what the lane listens to.
    fn show(&self) {
        let mut names: Vec<&str> = self.sources.iter().map(|s| s.name.as_str()).collect();
        names.dedup();
        let source = (!names.is_empty()).then(|| names.join(", "));
        let problem = if self.out.is_broken {
            Some("Windows' sound encoder does not start, so this track stays empty.".to_string())
        } else {
            self.problem.clone()
        };
        let now = (source.as_deref().map(for_the_user), problem.as_deref().map(for_the_user));
        let before = {
            let now = now.clone();
            // The recorder's thread may be waiting to read this: nothing slow in here.
            let mut status = self.out.shown.status.lock();
            status.recording = source.is_some() && !self.out.is_broken;
            (
                std::mem::replace(&mut status.source, now.0),
                std::mem::replace(&mut status.problem, now.1),
            )
        };
        if before != now {
            tracing::info!(
                "Track {}: listening to {}. {}",
                self.out.track_name,
                for_the_log(source.as_deref().unwrap_or("nothing")),
                for_the_log(problem.as_deref().unwrap_or_default()),
            );
        }
    }

    fn warn(&mut self, message: String) {
        warn_throttled(&mut self.last_warn, &self.out.track_name, &for_the_log(&message));
    }
}

/// The last warning of a lane and when it was given.
type LastWarn = Option<(Instant, String)>;

/// A microphone that cannot be opened is tried again every second, for hours perhaps: the same
/// warning is repeated every ten minutes, not every time.
fn warn_throttled(last: &mut LastWarn, track_name: &str, message: &str) {
    let is_news = last.as_ref().map_or(true, |(at, said)| {
        said != message || at.elapsed() >= Duration::from_secs(600)
    });
    if is_news {
        tracing::warn!("Track {track_name}: {message}");
        *last = Some((Instant::now(), message.to_string()));
    }
}

/// Stands before and after a name in the sentences that are made here.
const MARK: char = '\u{1}';

/// The name of a device or a program as it goes into a sentence. Such a name can be the
/// user's own ("Mira's AirPods"), so in the log it stands between quotes: what is quoted
/// there is left out of the report about a problem.
fn named(name: &str) -> String {
    format!("{MARK}{name}{MARK}")
}

fn for_the_user(sentence: &str) -> String {
    sentence.replace(MARK, "")
}

fn for_the_log(sentence: &str) -> String {
    sentence.replace(MARK, "\"")
}

/// What players call a program: "Discord" for Discord.exe.
fn program_name(exe_name: &str) -> String {
    let name = match exe_name.len().checked_sub(4) {
        Some(at) if exe_name.as_bytes()[at..].eq_ignore_ascii_case(b".exe") => &exe_name[..at],
        _ => exe_name,
    };
    match name.to_ascii_lowercase().as_str() {
        "ts3client_win64" | "ts3client_win32" => "TeamSpeak",
        "discordptb" => "Discord PTB",
        "discordcanary" => "Discord Canary",
        _ => name,
    }
    .to_string()
}

/// Why a device does not record, for the user.
fn cannot_open(name: &str, is_mic: bool, error: &anyhow::Error) -> String {
    let code = error.downcast_ref::<windows::core::Error>().map(|e| e.code());
    if is_mic && code == Some(E_ACCESSDENIED) {
        "Windows does not let apps use the microphone. Allow it in Windows Settings, under \
         Privacy & security, Microphone."
            .to_string()
    } else if code == Some(AUDCLNT_E_DEVICE_IN_USE) {
        format!("{name} is in use by another program that does not share it.")
    } else {
        format!("{name} cannot be opened.")
    }
}

/// The chosen microphone (or any at all) is not there; `used` takes its place.
fn microphone_missing(chosen: Option<&str>, used: Option<&str>) -> String {
    match (chosen, used) {
        (Some(chosen), Some(used)) => {
            format!("{chosen} is not connected. {used} is recorded instead.")
        }
        (Some(chosen), None) => format!("{chosen} is not connected."),
        (None, _) => "No microphone is connected.".to_string(),
    }
}

/// The Game track holds more than the game: `instead`.
fn game_not_alone(instead: &str) -> String {
    let mut instead = instead.to_string();
    if let Some(first) = instead.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    format!("This game's sound cannot be recorded on its own. {instead} is recorded instead.")
}

/// Voice programs that run and are not recorded.
fn voice_problem(refused: &[String], too_many: &[String]) -> Option<String> {
    let mut sentences = Vec::new();
    if !refused.is_empty() {
        sentences.push(format!("The sound of {} cannot be recorded.", refused.join(", ")));
    }
    if !too_many.is_empty() {
        sentences.push(format!(
            "Only {MAX_VOICE_PROGRAMS} voice programs fit on this track. Left out: {}.",
            too_many.join(", ")
        ));
    }
    (!sentences.is_empty()).then(|| sentences.join(" "))
}

/// While this lives, Windows runs the thread ahead of ordinary ones, as it does for programs
/// that play music. Without it a game that keeps every core busy can hold the lane up until
/// sound is lost.
struct AudioPriority(HANDLE);

impl AudioPriority {
    fn take() -> Option<Self> {
        let mut task_index = 0u32;
        unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut task_index) }
            .inspect_err(|e| tracing::debug!("No audio priority for a sound thread: {e}"))
            .ok()
            .map(Self)
    }
}

impl Drop for AudioPriority {
    fn drop(&mut self) {
        unsafe {
            let _ = AvRevertMmThreadCharacteristics(self.0);
        }
    }
}

/// Turns the frames of a lane into AAC and sends each with the time it belongs to.
struct Output {
    track_index: u8,
    track_name: Arc<str>,
    kbps: u32,
    shown: Arc<Shown>,
    tx: Sender<EncodedAudioPacket>,
    encoder: Option<MfAacEncoder>,
    /// The frames that are inside the encoder, oldest first: their numbers and how loud they
    /// are. It keeps the newest two to itself until more follows.
    inside: VecDeque<(i64, f32)>,
    aac: Vec<Vec<u8>>,
    /// After trouble with the encoder: when to try a new one.
    next_try: Option<Instant>,
    /// The encoder does not even start.
    is_broken: bool,
    /// Nobody takes the packets any more.
    is_closed: bool,
    last_warn: LastWarn,
}

impl Output {
    fn new(
        track_index: u8,
        track_name: &str,
        kbps: u32,
        shown: Arc<Shown>,
        tx: Sender<EncodedAudioPacket>,
    ) -> Self {
        Self {
            track_index,
            track_name: Arc::from(track_name),
            kbps,
            shown,
            tx,
            encoder: None,
            inside: VecDeque::with_capacity(4),
            aac: Vec::with_capacity(4),
            next_try: None,
            is_broken: false,
            is_closed: false,
            last_warn: None,
        }
    }

    /// Takes the next frame, sound or silence. A frame that cannot be encoded is a gap in the
    /// track and nothing more: the ones after it still have their right time.
    fn feed(&mut self, frame: i64, pcm: &[i16]) {
        let rms_db = loudness_db(pcm);
        update_smoothed_peak_db(&self.shown.peak_db, rms_db);
        self.start_encoder_if_needed();
        let Some(encoder) = &mut self.encoder else {
            return;
        };
        self.inside.push_back((frame, rms_db));
        match encoder.encode_into(pcm, &mut self.aac) {
            Ok(()) => self.send(),
            Err(e) => {
                // A failed call can leave the encoder refusing everything that follows, so a
                // new one takes over. What was inside is lost.
                let message = format!("AAC encode failed, restarting encoder: {e:#}");
                warn_throttled(&mut self.last_warn, &self.track_name, &message);
                self.inside.clear();
                self.encoder = None;
                self.next_try = Some(Instant::now() + Duration::from_millis(100));
            }
        }
    }

    fn start_encoder_if_needed(&mut self) {
        if self.encoder.is_some() || self.next_try.is_some_and(|at| Instant::now() < at) {
            return;
        }
        match MfAacEncoder::new(self.kbps) {
            Ok(encoder) => {
                self.encoder = Some(encoder);
                self.is_broken = false;
            }
            Err(e) => {
                tracing::error!("Track {}: failed to start the AAC encoder: {e:#}", self.track_name);
                self.is_broken = true;
                self.next_try = Some(Instant::now() + Duration::from_secs(10));
            }
        }
    }

    fn send(&mut self) {
        for data in self.aac.drain(..) {
            let Some((frame, rms_db)) = self.inside.pop_front() else {
                break;
            };
            let (pts_us, duration_us) = frame_times_us(frame);
            let sent = self.tx.try_send(EncodedAudioPacket {
                track_index: self.track_index,
                track_name: self.track_name.clone(),
                data,
                pts_us,
                duration_us,
                rms_db,
            });
            match sent {
                Ok(()) => {}
                // Many seconds of sound are waiting to be taken. Waiting as well would only
                // make this lane late for the sound that is heard now.
                Err(TrySendError::Full(_)) => warn_throttled(
                    &mut self.last_warn,
                    &self.track_name,
                    "the recorder does not take the sound, leaving it out",
                ),
                Err(TrySendError::Disconnected(_)) => self.is_closed = true,
            }
        }
    }

    /// Sends what the encoder still holds and lets go of it.
    fn close(&mut self) {
        if let Some(mut encoder) = self.encoder.take() {
            match encoder.flush() {
                Ok(aac) => {
                    self.aac = aac;
                    self.send();
                }
                Err(e) => tracing::debug!("Track {}: AAC flush failed: {e:#}", self.track_name),
            }
        }
        self.inside.clear();
        self.shown.peak_db.store((-96.0_f32).to_bits(), Ordering::Relaxed);
    }
}

/// How loud the louder half of a frame is: 10 ms, so that a single shot counts in full.
fn loudness_db(pcm: &[i16]) -> f32 {
    let mut loudest = 0.0_f64;
    for half in pcm.chunks(pcm.len().div_ceil(2).max(1)) {
        let energy: f64 = half.iter().map(|&s| (s as f64 / 32_768.0).powi(2)).sum();
        loudest = loudest.max(energy / half.len() as f64);
    }
    let rms = loudest.sqrt() as f32;
    if rms > 1e-6 {
        20.0 * rms.log10()
    } else {
        -96.0
    }
}

fn update_smoothed_peak_db(peak_atom: &AtomicU32, sample_db: f32) {
    let target = if sample_db.is_finite() {
        sample_db.clamp(-96.0, 0.0)
    } else {
        -96.0
    };
    let prev = f32::from_bits(peak_atom.load(Ordering::Relaxed));
    let next = if target >= prev {
        prev + (target - prev) * 0.65
    } else {
        prev + (target - prev) * 0.15
    }
    .clamp(-96.0, 0.0);
    peak_atom.store(next.to_bits(), Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::{bounded, Receiver};

    #[test]
    fn game_fallback_retries_three_times_per_game_then_stays() {
        let secs = |s| Some(Duration::from_secs(s));
        let mut retry = GameFallbackRetry::default();
        assert_eq!(retry.next_wait(100, false), secs(10));
        assert_eq!(retry.next_wait(100, true), secs(30));
        assert_eq!(retry.next_wait(100, true), secs(90));
        assert_eq!(retry.next_wait(100, true), None, "no endless retry loop for one game");
        assert_eq!(retry.next_wait(100, false), None);
        // A new game starts fresh, whatever happened to the stream before.
        assert_eq!(retry.next_wait(200, true), secs(10));
    }

    #[test]
    fn a_device_change_on_the_fallback_does_not_use_up_a_retry() {
        let secs = |s| Some(Duration::from_secs(s));
        let mut retry = GameFallbackRetry::default();
        assert_eq!(retry.next_wait(100, false), secs(10));
        // A headset is plugged in and out: the fallback stream is reopened each time.
        for _ in 0..5 {
            assert_eq!(retry.next_wait(100, false), secs(10), "a reopen is not a failed retry");
        }
        // The wait ran out and per-process capture failed again: the next wait is longer.
        assert_eq!(retry.next_wait(100, true), secs(30));
        assert_eq!(retry.next_wait(100, false), secs(30));
        assert_eq!(retry.next_wait(100, true), secs(90));
        assert_eq!(retry.next_wait(100, false), secs(90));
        assert_eq!(retry.next_wait(100, true), None);
        // Per-process capture then worked for a while (the game was restarted into another
        // mode, say): trouble after that starts with the short wait again.
        retry.capture_worked();
        assert_eq!(retry.next_wait(100, false), secs(10));
        assert_eq!(retry.next_wait(100, true), secs(30));
    }

    #[test]
    fn a_track_keeps_its_number_when_another_track_is_switched_off() {
        let mut cfg = AudioConfig {
            capture_game_track: true,
            capture_voice_track: true,
            capture_mic_track: true,
            capture_other_desktop_track: true,
            ..AudioConfig::default()
        };
        assert_eq!(
            planned_audio_tracks(&cfg),
            [(0, "Game"), (1, "Voice"), (2, "Microphone"), (3, "Other")]
        );
        // Voice off: the microphone used to become track 1, the number Voice had.
        cfg.capture_voice_track = false;
        assert_eq!(planned_audio_tracks(&cfg), [(0, "Game"), (2, "Microphone"), (3, "Other")]);
        cfg.capture_game_track = false;
        cfg.capture_other_desktop_track = false;
        assert_eq!(planned_audio_tracks(&cfg), [(2, "Microphone")]);
        cfg.capture_mic_track = false;
        assert!(planned_audio_tracks(&cfg).is_empty());
    }

    #[test]
    fn peak_db_smoother_attacks_and_decays_smoothly() {
        let atom = AtomicU32::new((-96.0_f32).to_bits());
        update_smoothed_peak_db(&atom, -6.0);
        let after_attack = f32::from_bits(atom.load(Ordering::Relaxed));
        assert!(after_attack > -45.0 && after_attack < -6.0, "got {after_attack}");

        for _ in 0..10 {
            update_smoothed_peak_db(&atom, -6.0);
        }
        let settled = f32::from_bits(atom.load(Ordering::Relaxed));
        assert!((settled - (-6.0)).abs() < 0.1, "got {settled}");

        update_smoothed_peak_db(&atom, -96.0);
        let after_decay = f32::from_bits(atom.load(Ordering::Relaxed));
        assert!(after_decay < settled && after_decay > -30.0, "got {after_decay}");
    }

    #[test]
    fn a_short_loud_sound_counts_in_full() {
        assert_eq!(loudness_db(&[0; 2048]), -96.0);
        assert_eq!(loudness_db(&[]), -96.0);
        // Half of full scale is -6 dB, whether it lasts for the whole frame or for half of it.
        let mut pcm = [16_384i16; 2048];
        assert!((loudness_db(&pcm) + 6.02).abs() < 0.01);
        pcm[..1024].fill(0);
        assert!((loudness_db(&pcm) + 6.02).abs() < 0.01);
    }

    #[test]
    fn a_problem_is_said_in_words_a_player_can_use() {
        let windows_error =
            |code| anyhow::Error::from(windows::core::Error::from(code)).context("Initialize failed");
        assert_eq!(
            cannot_open("Headset", true, &windows_error(E_ACCESSDENIED)),
            "Windows does not let apps use the microphone. Allow it in Windows Settings, under \
             Privacy & security, Microphone."
        );
        assert_eq!(
            cannot_open("Headset", true, &windows_error(AUDCLNT_E_DEVICE_IN_USE)),
            "Headset is in use by another program that does not share it."
        );
        assert_eq!(
            cannot_open("Speakers", false, &windows_error(E_ACCESSDENIED)),
            "Speakers cannot be opened."
        );
        assert_eq!(cannot_open("Headset", true, &anyhow::anyhow!("odd")), "Headset cannot be opened.");

        assert_eq!(
            microphone_missing(Some("Headset"), Some("Webcam")),
            "Headset is not connected. Webcam is recorded instead."
        );
        assert_eq!(microphone_missing(Some("Headset"), None), "Headset is not connected.");
        assert_eq!(microphone_missing(None, None), "No microphone is connected.");
        assert_eq!(
            game_not_alone("the whole PC"),
            "This game's sound cannot be recorded on its own. The whole PC is recorded instead."
        );

        let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(voice_problem(&[], &[]), None);
        assert_eq!(
            voice_problem(&names(&["TeamSpeak"]), &[]).unwrap(),
            "The sound of TeamSpeak cannot be recorded."
        );
        assert_eq!(
            voice_problem(&[], &names(&["Mumble", "Skype"])).unwrap(),
            "Only 4 voice programs fit on this track. Left out: Mumble, Skype."
        );
    }

    #[test]
    fn a_name_is_quoted_in_the_log_and_not_for_the_user() {
        let both = |sentence: &str| (for_the_user(sentence), for_the_log(sentence));
        let (headset, webcam) = (named("Headset (Mira's AirPods)"), named("Webcam"));
        let (user, log) = both(&microphone_missing(Some(&headset), Some(&webcam)));
        assert_eq!(user, "Headset (Mira's AirPods) is not connected. Webcam is recorded instead.");
        assert_eq!(log, "\"Headset (Mira's AirPods)\" is not connected. \"Webcam\" is recorded instead.");
        let (user, log) = both(&game_not_alone(&format!("everything except {}", named("Discord"))));
        assert!(user.ends_with("Everything except Discord is recorded instead."), "{user}");
        assert!(log.ends_with("Everything except \"Discord\" is recorded instead."), "{log}");
        // Without a name there is nothing to hide.
        let (user, log) = both(&game_not_alone("the whole PC"));
        assert_eq!(user, log);
    }

    #[test]
    fn a_voice_program_has_the_name_players_know() {
        for (exe_name, name) in [
            ("Discord.exe", "Discord"),
            ("DiscordPTB.exe", "Discord PTB"),
            ("ts3client_win64.exe", "TeamSpeak"),
            ("TeamSpeak.EXE", "TeamSpeak"),
            ("mumble", "mumble"),
            ("Überchat.exe", "Überchat"),
            ("exe", "exe"),
        ] {
            assert_eq!(program_name(exe_name), name);
        }
    }

    #[test]
    fn a_lane_that_is_not_needed_sleeps_until_it_is() {
        let control = Arc::new(Control::default());
        control.change(|wanted| wanted.capturing = false);
        let known = control.wanted();
        // With a limit it comes back by itself.
        assert_eq!(control.wait(known, Some(Duration::from_millis(5))), known);
        let sleeper = {
            let control = control.clone();
            thread::spawn(move || control.wait(known, None))
        };
        thread::sleep(Duration::from_millis(50));
        // The same again is no news.
        control.change(|wanted| wanted.capturing = false);
        thread::sleep(Duration::from_millis(50));
        assert!(!sleeper.is_finished());
        control.change(|wanted| wanted.capturing = true);
        assert!(sleeper.join().unwrap().capturing);
        // What changed before the lane looked is not slept over.
        assert!(control.wait(known, None).capturing);
    }

    fn output(queue: usize) -> (Output, Receiver<EncodedAudioPacket>) {
        let (tx, rx) = bounded(queue);
        (Output::new(1, "Voice", 128, Arc::new(Shown::new("Voice")), tx), rx)
    }

    #[test]
    fn frames_keep_their_time_across_a_gap() {
        let (mut out, rx) = output(256);
        let silence = [0i16; 2048];
        let fed: Vec<i64> = (100..110).chain(5_000..5_010).collect();
        for &frame in &fed {
            out.feed(frame, &silence);
        }
        // The encoder still holds the newest ones. Closing the lane sends them too.
        assert!(rx.len() < fed.len());
        out.close();
        let packets: Vec<EncodedAudioPacket> = rx.try_iter().collect();
        assert_eq!(packets.len(), fed.len());
        for (packet, &frame) in packets.iter().zip(&fed) {
            assert_eq!((packet.pts_us, packet.duration_us), frame_times_us(frame));
            assert!(!packet.data.is_empty());
        }
        // And it can be used again afterwards.
        out.feed(9_000, &silence);
        out.close();
        assert_eq!(rx.recv().unwrap().pts_us, frame_times_us(9_000).0);
    }

    #[test]
    fn a_failure_of_the_encoder_in_silence_does_not_shift_what_follows() {
        let (mut out, rx) = output(256);
        let silence = [0i16; 2048];
        for frame in 0..20 {
            if frame == 10 {
                out.encoder.as_mut().unwrap().fail_next = true;
            }
            out.feed(frame, &silence);
            // The pause before the next attempt is over.
            out.next_try = None;
        }
        out.close();
        let times: Vec<i64> = rx.try_iter().map(|packet| packet.pts_us).collect();
        // Lost: the frame that failed and the two that were still inside. Not lost: the time
        // of the ones after it.
        let expected: Vec<i64> = (0..8).chain(11..20).map(|frame| frame_times_us(frame).0).collect();
        assert_eq!(times, expected);
    }

    #[test]
    fn a_recorder_that_takes_nothing_does_not_hold_the_lane_up() {
        let (mut out, rx) = output(2);
        let silence = [0i16; 2048];
        let started = Instant::now();
        for frame in 0..200 {
            out.feed(frame, &silence);
        }
        // Waiting for the queue used to take 200 ms for every packet.
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        // The first ones wait there, and once they are taken it goes on with the right time.
        let waiting: Vec<i64> = rx.try_iter().map(|packet| packet.pts_us).collect();
        assert_eq!(waiting, [frame_times_us(0).0, frame_times_us(1).0]);
        out.feed(200, &silence);
        assert_eq!(rx.recv().unwrap().pts_us, frame_times_us(198).0);
        assert!(!out.is_closed);
        drop(rx);
        out.feed(201, &silence);
        assert!(out.is_closed);
    }

    /// The whole way, with the sound of this test program itself, which plays none: no
    /// microphone is opened and nothing else on the PC is listened to.
    #[test]
    fn a_lane_records_pauses_and_goes_on_at_the_right_time() {
        let own = std::env::current_exe().unwrap();
        let cfg = AudioConfig {
            capture_game_track: false,
            capture_voice_track: true,
            capture_mic_track: false,
            capture_other_desktop_track: false,
            voice_app_executables: vec![own.to_string_lossy().into_owned()],
            ..AudioConfig::default()
        };
        let (tx, rx) = bounded(2048);
        let started_us = qpc_now_us();
        let lanes = AudioCaptureManager::start(&cfg, tx).unwrap();
        let wait_for = |recording: bool| {
            let since = Instant::now();
            while lanes.lanes()[0].recording != recording {
                if since.elapsed() > Duration::from_secs(5) {
                    return None;
                }
                thread::sleep(Duration::from_millis(1));
            }
            Some(since.elapsed())
        };
        let Some(opened_in) = wait_for(true) else {
            eprintln!("skipped, no sound service here: {:?}", lanes.lanes());
            return;
        };
        let status = &lanes.lanes()[0];
        assert_eq!(status.name, "Voice");
        assert_eq!(status.problem, None);
        assert!(status.source.as_deref().unwrap().starts_with("lumaclip_audio"), "{status:?}");

        thread::sleep(Duration::from_millis(600));
        lanes.set_capturing(false);
        let closed_in = wait_for(false).expect("the lane should let go of its source");
        assert_eq!(lanes.lanes()[0].source, None);
        thread::sleep(Duration::from_millis(100));
        let before: Vec<i64> = rx.try_iter().map(|packet| packet.pts_us).collect();
        assert!(before.len() > 20, "{} packets in 600 ms", before.len());
        assert!((before[0] - started_us).abs() < 100_000);

        // Nothing is sent while it is closed.
        thread::sleep(Duration::from_millis(1_200));
        assert!(rx.is_empty());
        let resumed_us = qpc_now_us();
        lanes.set_capturing(true);
        let opened_again_in = wait_for(true).expect("the lane should open its source again");
        thread::sleep(Duration::from_millis(400));
        eprintln!("opened in {opened_in:?}, closed in {closed_in:?}, opened again in {opened_again_in:?}");
        drop(lanes);
        let after: Vec<i64> = rx.try_iter().map(|packet| packet.pts_us).collect();
        assert!(after.len() > 10, "{} packets in 400 ms", after.len());
        assert!((after[0] - resumed_us).abs() < 150_000, "{} us", after[0] - resumed_us);
        // The pause is a gap of whole frames; everything else follows without one.
        for times in [&before, &after] {
            for pair in times.windows(2) {
                assert!((21_333..=21_334).contains(&(pair[1] - pair[0])), "{pair:?}");
            }
        }
        let frames = (after[0] - before[0]) as f64 * 3.0 / 64_000.0;
        assert!((frames - frames.round()).abs() < 0.001, "{frames}");
    }
}
