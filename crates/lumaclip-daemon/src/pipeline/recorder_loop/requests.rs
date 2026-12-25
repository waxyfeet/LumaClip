//! What the user asks for: saves, recordings, marks, pictures, other settings.
//!
//! A save cannot always be handed over at once. While a whole monitor is recorded, the
//! newest footage waits until it is known that no private window was to be seen, and a drive
//! that was asleep has to wake up first. Such a request waits here, and the recorder goes on.

use super::*;
use crate::health::{nothing_to_save, why_not_now, CLIPS_FOLDER_AWAY};

/// A recording that begins with less room than this would soon be over.
const MANUAL_RECORD_MIN_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// A key that is held or hit twice asks for one save, and for one picture.
const ONE_SAVE_WITHIN: Duration = Duration::from_millis(1500);
const ONE_PICTURE_WITHIN: Duration = Duration::from_millis(500);
/// Loud moments this close to another mark are the same moment.
pub(super) const MARKS_APART_US: i64 = 10_000_000;
/// The windows are looked at four times a second. Without an answer for this long, what is
/// not known to be clean is left out.
const LOOK_ANSWERS_WITHIN: Duration = Duration::from_secs(2);
/// One that has gone to sleep needs up to ten seconds.
const DRIVE_ANSWERS_WITHIN: Duration = Duration::from_secs(20);
const TEST_CLIP_WITHIN: Duration = Duration::from_secs(15);

type SaveReply = Option<Sender<Result<(String, PathBuf)>>>;

/// Footage that is asked for and could not be handed over yet.
pub(super) enum Waiting {
    Save { secs: u32, footage: Footage, reply: SaveReply, ticket: SaveTicket },
    Proof { secs: u32, reply: Sender<Result<ReplayOrder>> },
}

/// See [`RecorderHandle::capture_test_clip_blocking`].
pub(super) struct TestClip {
    secs: u32,
    pub(super) pictures: u32,
    until: Instant,
    reply: Sender<Result<(String, PathBuf)>>,
}

#[derive(Default)]
pub(super) struct Shots {
    asked: Option<ScreenshotRequest>,
    /// Being copied out of the graphics card, with the time of its picture.
    in_flight: Option<(i64, ScreenshotInFlight)>,
    last_key_at: Option<Instant>,
    being_saved: Arc<AtomicUsize>,
}

impl Shots {
    pub(super) fn is_busy(&self) -> bool {
        self.asked.is_some() || self.in_flight.is_some()
    }
}

impl Recorder {
    pub(super) fn obey(&mut self, command: PipelineCommand) {
        self.has_news = true;
        match command {
            PipelineCommand::SaveReplay { duration_secs, reply } => {
                self.save_replay(duration_secs, reply);
            }
            PipelineCommand::Proof { secs, reply } => self.prove(secs, reply),
            PipelineCommand::CaptureTestClip { secs, reply } => {
                if self.test.is_some() {
                    let _ = reply.send(Err(anyhow!("A test clip is being recorded already.")));
                } else {
                    let until = Instant::now() + TEST_CLIP_WITHIN;
                    self.test = Some(TestClip { secs: secs.clamp(1, 10), pictures: 0, until, reply });
                }
            }
            PipelineCommand::DropMarker { label } => self.mark(label),
            PipelineCommand::TakeScreenshot { reply } => self.ask_for_a_picture(reply),
            PipelineCommand::SetPaused(is_paused) => self.pause = is_paused.then_some(Pause::ByHand),
            PipelineCommand::PauseUntilNextGame => {
                let pid = self.look.game.as_ref().map_or(0, |game| game.pid);
                self.pause = Some(Pause::UntilNextGame(pid));
            }
            PipelineCommand::ToggleManualRecord => self.toggle_recording(),
            PipelineCommand::UpdateConfig(wanted) => self.follow(*wanted),
            // What they ask for is not in the message: it only ends the waiting.
            PipelineCommand::Trial | PipelineCommand::Shutdown => {}
        }
    }

    /// To be called on every turn.
    pub(super) fn look_after_requests(&mut self, now: Instant) {
        if self.is_ending || self.recording_ends_at.is_some() {
            self.end_recording_if_due(now);
        }
        if !self.waiting.is_empty() {
            self.serve_waiting(now);
        }
        if self.shots.is_busy() {
            self.look_after_picture();
        }
        if self.test.is_some() {
            self.look_after_test(now);
        }
    }

    /// Whether the replay holds something, or will as soon as it is written.
    pub(super) fn has_footage(&self) -> bool {
        self.reel.store.has_footage() || (self.reel.waits() && !self.reel.store.begins_anew())
    }

    /// The footage of a closed game can be saved until there is something of the next one.
    /// `Some`: what is in the replay now, with the newest pictures.
    fn newest_footage(&mut self, secs: u32) -> Option<Footage> {
        let is_older = self.reel.store.begins_anew();
        if !is_older {
            self.end_piece(Next::Pictures);
        }
        if !self.has_footage() {
            return None;
        }
        let silent = self.sound.missing_in(secs.min(self.reel.store.ready_secs().max(1)));
        let kept = self.kept.as_ref().map(|kept| &kept.session);
        let session = self.session.as_ref().filter(|_| !is_older).or(kept);
        Some(session.map(|session| session.footage(silent)).unwrap_or_default())
    }

    fn save_replay(&mut self, secs: Option<u32>, reply: SaveReply) {
        let now = Instant::now();
        let secs = secs.unwrap_or(self.cfg.buffer.replay_duration_secs);
        if reply.is_none() && self.is_the_same_press(secs, now) {
            tracing::info!("The save key was pressed twice for one save");
            return;
        }
        let Some(footage) = self.newest_footage(secs) else {
            return self.refuse_save(reply);
        };
        // Said now, before the newest footage is even written: until the clip is in the
        // library this is the only sign that the key did something.
        let ticket = self.shared.ui.begin_save(SaveKind::Replay, &footage.game_name);
        if reply.is_none() {
            self.last_save = Some((now, secs, ticket.save_id.clone()));
        }
        self.waiting.push_back((now, Waiting::Save { secs, footage, reply, ticket }));
        self.serve_waiting(now);
    }

    /// Once the first save is done, a second press is a new wish.
    fn is_the_same_press(&self, secs: u32, now: Instant) -> bool {
        self.last_save.as_ref().is_some_and(|(at, for_secs, id)| {
            now.duration_since(*at) < ONE_SAVE_WITHIN
                && *for_secs == secs
                && self.shared.ui.saves_in_progress().iter().any(|save| save.save_id == *id)
        })
    }

    fn refuse_save(&mut self, reply: SaveReply) {
        let message = nothing_to_save(&self.facts());
        tracing::info!("Nothing to save ({:?})", self.shared.telemetry.read().state);
        match reply {
            Some(reply) => {
                let _ = reply.send(Err(anyhow!(message)));
            }
            None => self.shared.ui.notify(DaemonUiEvent::NothingToSave { message }),
        }
    }

    fn prove(&mut self, secs: u32, reply: Sender<Result<ReplayOrder>>) {
        if self.newest_footage(secs).is_none() {
            let _ = reply.send(Err(anyhow!(nothing_to_save(&self.facts()))));
            return;
        }
        let now = Instant::now();
        self.waiting.push_back((now, Waiting::Proof { secs, reply }));
        self.serve_waiting(now);
    }

    /// Hands over what was asked for, as far as it is there by now.
    pub(super) fn serve_waiting(&mut self, now: Instant) {
        while let Some((asked, _)) = self.waiting.front() {
            let waited = now.saturating_duration_since(*asked);
            // What waits of the next game is not what was asked for.
            if self.reel.waits() && !self.reel.store.begins_anew() {
                if waited < LOOK_ANSWERS_WITHIN {
                    return;
                }
                let light = self.light();
                self.reel.keep_only_clean(light);
            }
            // Nothing may be left when a private window has come up.
            let has_footage = self.reel.store.has_footage();
            if has_footage && !self.reel.store.is_open() && waited < DRIVE_ANSWERS_WITHIN {
                return;
            }
            let Some((_, request)) = self.waiting.pop_front() else { return };
            self.serve(request);
        }
    }

    fn serve(&mut self, request: Waiting) {
        let has_footage = self.reel.store.has_footage();
        let order = |secs| self.reel.store.order(secs).filter(|_| has_footage);
        match request {
            Waiting::Save { secs, footage, reply, ticket } => {
                let Some(order) = order(secs) else {
                    drop(ticket);
                    return self.refuse_save(reply);
                };
                // Ordered here, on the thread that sends the footage off: from now on
                // neither another game nor the end of the recorder can take it away.
                let job = spawn_replay_save_job(
                    order,
                    secs,
                    footage,
                    self.cfg.clone(),
                    self.shared.paths.clone(),
                    reply.is_none(),
                    self.shared.ui.clone(),
                    reply,
                    ticket,
                );
                self.shared.save_workers.lock().extend(job);
            }
            Waiting::Proof { secs, reply } => {
                let order = order(secs);
                let _ = reply.send(order.ok_or_else(|| anyhow!(nothing_to_save(&self.facts()))));
            }
        }
    }

    /// The recorder ends: nobody is left waiting for an answer.
    pub(super) fn refuse_what_waits(&mut self) {
        const WHY: &str = "The recorder was stopped.";
        for (_, request) in std::mem::take(&mut self.waiting) {
            match request {
                Waiting::Save { reply: Some(reply), .. } => {
                    let _ = reply.send(Err(anyhow!(WHY)));
                }
                Waiting::Save { reply: None, ticket, .. } => {
                    drop(ticket);
                    let message = format!("The clip was not saved. {WHY}");
                    self.shared.ui.notify(DaemonUiEvent::PipelineError { message });
                }
                Waiting::Proof { reply, .. } => {
                    let _ = reply.send(Err(anyhow!(WHY)));
                }
            }
        }
        if let Some(test) = self.test.take() {
            let _ = test.reply.send(Err(anyhow!(WHY)));
        }
        self.refuse_picture(WHY);
    }

    pub(super) fn is_recording(&self) -> bool {
        self.reel.store.recording().is_some()
    }

    fn toggle_recording(&mut self) {
        if self.is_ending {
            // The key was hit twice.
            return;
        }
        if self.is_recording() {
            return self.stop_recording();
        }
        if let Err(why) = self.start_recording() {
            // The reason can hold the name of a program.
            tracing::info!("The recording did not start ({:?})", self.shared.telemetry.read().state);
            let message = format!("The recording did not start: {why}");
            self.shared.ui.notify(DaemonUiEvent::PipelineError { message });
        }
    }

    fn start_recording(&mut self) -> Result<(), String> {
        // Who wants to record the desktop does not want to wait until the game is forgotten.
        self.desktop_from = None;
        let Some(subject) = self.subject(Instant::now()) else {
            return Err("no game is being recorded. To record without one, turn on \"Record the \
                        desktop too\" in Settings."
                .into());
        };
        let facts = self.facts();
        let stands_still = self.obstacle.is_some() || self.pause.is_some() || self.is_locked;
        if stands_still || facts.failures.iter().any(|why| why.code != CLIPS_FOLDER_AWAY) {
            return Err(why_not_now(&facts));
        }
        let folder = &self.folders.recordings;
        if self.folders.free_bytes.is_some_and(|free| free < MANUAL_RECORD_MIN_FREE_BYTES) {
            return Err(format!(
                "{} has less than 2 GB left. Make room there, or choose another folder under \
                 \"Where the replay waits\" in Settings.",
                drive_name(folder)
            ));
        }
        let path = folder.join(format!("manual_{}.luma", Uuid::new_v4().simple()));
        self.reel.store.start_recording(&path).map_err(|e| format!("{e:#}."))?;
        note_new_recording(&path, subject.name(), subject.exe(), &self.shared.paths);
        tracing::info!("Recording until it is stopped, at {}", path.display());
        (self.recording_ends_at, self.recording_ended) = (None, None);
        self.lookout.ask(|wishes| wishes.keep_game = true);
        self.shared.ui.notify(DaemonUiEvent::ManualRecordToggled { recording: true });
        Ok(())
    }

    fn stop_recording(&mut self) {
        self.end_piece(Next::Pictures);
        self.is_ending = true;
        self.end_recording_if_due(Instant::now());
    }

    pub(super) fn end_recording_if_due(&mut self, now: Instant) {
        self.is_ending |= self.recording_ends_at.is_some_and(|at| now >= at);
        // Its last piece still has to get into it.
        if self.is_ending && !self.reel.waits() {
            self.end_recording();
        }
    }

    /// The recording is over, however that came about: what is written of it is saved.
    pub(super) fn end_recording(&mut self) {
        (self.is_ending, self.recording_ends_at) = (false, None);
        let Some(recording) = self.reel.store.end_recording() else { return };
        let lasted = recording.since.elapsed().as_secs() as u32;
        let session = self.session.as_ref().or(self.kept.as_ref().map(|kept| &kept.session));
        let silent = self.sound.missing_in(lasted);
        let mut footage = session.map(|session| session.footage(silent)).unwrap_or_default();
        footage.gaps.retain(|gap| gap.to > recording.began);
        footage.began = Some(recording.began);
        let job = spawn_manual_save_job(
            recording.file,
            footage,
            self.cfg.clone(),
            self.shared.paths.clone(),
            self.shared.ui.clone(),
        );
        self.shared.save_workers.lock().extend(job);
        self.lookout.ask(|wishes| wishes.keep_game = false);
        self.shared.ui.notify(DaemonUiEvent::ManualRecordToggled { recording: false });
        self.has_news = true;
    }

    /// Once a second: a recording ends by itself when its drive is gone, and while there is
    /// still room on it for the finished clip.
    pub(super) fn look_after_recording(&mut self) {
        let Some(recording) = self.reel.store.recording().filter(|_| !self.is_ending) else { return };
        let why = match self.reel.store.recording_failure() {
            Some(failure) => failure.trim_end_matches('.').to_string(),
            None if self.folders.have_room_for(recording.bytes) => return,
            None => format!("{} is almost full", drive_name(&self.folders.recordings)),
        };
        let text = format!(
            "The recording stopped at {}, because {}. The part until then is saved.",
            clock(recording.since.elapsed().as_secs() as u32),
            in_a_sentence(&why)
        );
        tracing::error!("The recording has ended by itself: {why}");
        self.recording_ended = Some(problem("recording_ended", "", text, None));
        self.stop_recording();
    }

    /// Whether something would be lost if the recorder began again now.
    fn has_something_to_lose(&self) -> bool {
        self.has_footage() || self.is_recording() || self.reel.pictures() > 0
    }

    /// Other settings were saved.
    fn follow(&mut self, wanted: AppConfig) {
        self.wanted = wanted;
        self.use_a_codec_the_card_has();
        // What did not work may work now.
        self.retry = Retry::default();
        if self.has_something_to_lose() {
            return self.use_settings(usable_now(&self.cfg, &self.wanted));
        }
        if waits_for_next_game(&self.cfg, &self.wanted) {
            self.stop_camera("The recorder had stopped");
            self.session = None;
        }
        self.use_settings(self.wanted.clone());
    }

    /// Everything that differs from the settings in use follows them, and nothing else.
    pub(super) fn use_settings(&mut self, cfg: AppConfig) {
        let old = std::mem::replace(&mut self.cfg, cfg);
        let cfg = &self.cfg;
        self.lookout.ask(|wishes| wishes.follow(cfg));
        self.folder_watch.ask(|wishes| *wishes = FolderWishes::of(cfg, &self.shared.paths));
        self.sound.follow(&cfg.audio);
        let picture_of = |cfg: &AppConfig| {
            (cfg.video.capture_mode, cfg.video.monitor_id.clone(), cfg.video.monitor_index)
        };
        if picture_of(&old) != picture_of(cfg) {
            self.no_window = None;
            self.stop_camera("The recorder had stopped");
        } else if old.video.capture_cursor != cfg.video.capture_cursor {
            if let (Some(camera), Some(card)) = (&mut self.camera, &self.card) {
                camera.follow_pointer(card, &cfg.video);
            }
        }
        self.has_news = true;
    }

    /// A card without an encoder for the chosen video format records in the other one, and
    /// the settings say so from then on.
    pub(super) fn use_a_codec_the_card_has(&mut self) {
        let Some(card) = &self.card else { return };
        let codec = card.codec_for(self.wanted.video.codec);
        self.cfg.video.codec = card.codec_for(self.cfg.video.codec);
        if codec == self.wanted.video.codec {
            return;
        }
        tracing::warn!("This graphics card cannot record {:?}: it is {codec:?}", self.wanted.video.codec);
        self.wanted.video.codec = codec;
        self.shared.config.write().video.codec = codec;
        // Only the codec goes to the file: these settings can be older than what is in it.
        let (file, clips) = (self.shared.paths.config_file.clone(), self.wanted.buffer.clips_dir.clone());
        let write = move || {
            let written = AppConfig::update_on_disk(&file, clips, |on_disk| {
                std::mem::replace(&mut on_disk.video.codec, codec) != codec
            });
            if let Err(e) = written {
                tracing::warn!("The video format could not be noted in the settings: {e:#}");
            }
        };
        let _ = thread::Builder::new().name("lumaclip-settings".into()).spawn(write);
    }

    /// Marks this moment. What the user marks counts, however close to another mark.
    fn mark(&mut self, label: Option<String>) {
        if !self.is_rolling() || self.reel.ended_us().is_none() {
            let message = format!("No moment was marked: {}", why_not_now(&self.facts()));
            return self.shared.ui.notify(DaemonUiEvent::PipelineError { message });
        }
        self.last_mark_us = qpc_now_us();
        let timestamp_ms = (self.last_mark_us / 1000).max(0) as u64;
        tracing::info!("A moment was marked at {timestamp_ms} ms");
        let id = Uuid::new_v4().to_string();
        let name = label.clone().unwrap_or_else(|| "Moment marked".into());
        self.reel.mark(HighlightMarker { id, timestamp_ms, kind: MarkerKind::ManualPin, label });
        self.shared.ui.notify(DaemonUiEvent::MarkerDropped { label: name });
    }

    fn ask_for_a_picture(&mut self, reply: ScreenshotReply) {
        if reply.is_none() {
            let now = Instant::now();
            let last = self.shots.last_key_at.replace(now);
            if last.is_some_and(|last| now.duration_since(last) < ONE_PICTURE_WITHIN) {
                return;
            }
        }
        let refusal = if !self.is_rolling() {
            why_not_now(&self.facts())
        } else if self.shots.is_busy() {
            "the one before is still being taken".into()
        } else if self.shots.being_saved.load(Ordering::Relaxed) >= MAX_SCREENSHOTS_BEING_SAVED {
            "the ones before are still being saved".into()
        } else {
            self.shots.asked = Some(ScreenshotRequest { asked_at: Instant::now(), reply });
            return;
        };
        fail_screenshot(reply, &self.shared.ui, refusal.trim_end_matches('.'));
    }

    /// Takes this picture as it was captured, before it is scaled and converted for the
    /// video. Only the copy is ordered here.
    pub(super) fn photograph(&mut self, picture: &ID3D11Texture2D, at_us: i64) {
        let Some(request) = self.shots.asked.take() else { return };
        let (Some(camera), Some(card)) = (&self.camera, &self.card) else { return };
        let (width, height) = camera.captured_size();
        let grab = match PendingFrameGrab::begin(&card.gpu, picture, width, height) {
            Ok(grab) => grab,
            Err(e) => return fail_screenshot(request.reply, &self.shared.ui, &format!("{e:#}")),
        };
        let colours = camera.colours();
        if grab.format() == lumaclip_core::RawPixelFormat::RgbaF16 && !colours.is_hdr() {
            // A monitor that switches out of HDR hands out a few pictures that are still
            // made for it. The video skips them too.
            self.shots.asked = Some(request);
            return;
        }
        let subject = self.session.as_ref().map(|session| &session.subject);
        let meta = ScreenshotMeta {
            captured_in_hdr: colours.is_hdr(),
            sdr_white_nits: match colours {
                ColorSpaceEpoch::HdrRec2020Pq { sdr_white_level_nits, .. } => Some(sdr_white_level_nits),
                ColorSpaceEpoch::SdrRec709 => None,
            },
            game_name: subject.map_or("Desktop", Subject::name).into(),
            game_exe: subject.map_or("explorer.exe", Subject::exe).into(),
        };
        let in_flight = ScreenshotInFlight { grab, meta, reply: request.reply };
        self.shots.in_flight = Some((at_us, in_flight));
        if self.reel.is_watched {
            self.lookout.look_now();
        }
    }

    /// Gives up when no picture came, and hands it over once the graphics card has copied it
    /// and it is known that no private window is on it.
    fn look_after_picture(&mut self) {
        let is_too_late = |asked: &mut ScreenshotRequest| asked.asked_at.elapsed() > SCREENSHOT_STEP_TIMEOUT;
        if let Some(asked) = self.shots.asked.take_if(is_too_late) {
            fail_screenshot(asked.reply, &self.shared.ui, "no picture came from the screen");
        }
        if let Some(app) = &self.look.private_window {
            let why = format!("{app} is on screen");
            return self.refuse_picture(&why);
        }
        let Some((at_us, shot)) = self.shots.in_flight.take() else { return };
        let is_too_late = shot.grab.age() > SCREENSHOT_STEP_TIMEOUT;
        match shot.grab.is_ready() {
            Ok(true) if self.reel.is_clean(at_us) => {
                let job = spawn_screenshot_worker(
                    shot,
                    self.cfg.clone(),
                    self.shared.paths.clone(),
                    self.shared.ui.clone(),
                    Arc::clone(&self.shots.being_saved),
                );
                self.shared.save_workers.lock().extend(job);
            }
            Ok(_) if !is_too_late => self.shots.in_flight = Some((at_us, shot)),
            Ok(true) => {
                let why = "Windows did not say which windows can be seen on it";
                fail_screenshot(shot.reply, &self.shared.ui, why);
            }
            Ok(false) => {
                fail_screenshot(shot.reply, &self.shared.ui, "the graphics card did not hand it over");
            }
            Err(e) => fail_screenshot(shot.reply, &self.shared.ui, &format!("{e:#}")),
        }
    }

    pub(super) fn refuse_picture(&mut self, why: &str) {
        let why = why.trim_end_matches('.');
        if let Some(asked) = self.shots.asked.take() {
            fail_screenshot(asked.reply, &self.shared.ui, why);
        }
        if let Some((_, shot)) = self.shots.in_flight.take() {
            fail_screenshot(shot.reply, &self.shared.ui, why);
        }
    }

    fn look_after_test(&mut self, now: Instant) {
        let pictures = |test: &TestClip| test.secs * self.cfg.video.fps.max(1);
        // What there is of a closed game proves as much, and is not given up for a test.
        let is_there = self.session.is_none() && self.has_footage();
        if let Some(test) = self.test.take_if(|test| is_there || test.pictures >= pictures(test)) {
            self.has_news = true;
            self.save_replay(Some(test.secs), Some(test.reply));
        } else if let Some(test) = self.test.take_if(|test| now >= test.until) {
            self.has_news = true;
            let _ = test.reply.send(Err(anyhow!("No test clip was recorded: {}", why_not_now(&self.facts()))));
        }
    }
}

/// A sentence that goes on after "because". "Drive F: is full" does so in lower case.
pub(super) fn in_a_sentence(why: &str) -> String {
    match why.strip_prefix("Drive ") {
        Some(rest) => format!("drive {rest}"),
        None => why.to_string(),
    }
}
