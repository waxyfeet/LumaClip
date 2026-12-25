//! What the recorder says about itself: the light, the panel behind it, and the status that
//! the program reads. Put together when something has changed, and once a second.

use super::*;
use crate::health::{missing_sound, Facts, Known, CLIPS_FOLDER_AWAY, NO_FRAME_IS_WRONG_AFTER};

/// Counted since the recorder began with the game, or the screen, that it records now.
#[derive(Default)]
pub(super) struct Counted {
    pub(super) pictures: u64,
    late: u64,
    written_bytes: u64,
    card_memory_mb: f32,
}

impl EndedByItself {
    pub(super) fn told(&self) -> HealthProblem {
        let part = match self.outcome.get() {
            None => "The part until then is being saved.",
            Some(Outcome::Saved) => "The part until then is saved.",
            Some(Outcome::NotYet) => "The part until then is not saved yet.",
            Some(Outcome::Nothing) => "Nothing of it was recorded.",
        };
        problem("recording_ended", "", format!("{} {part}", self.why), None)
    }
}

impl Recorder {
    /// Once a second: what went to the drives, what the graphics card holds for LumaClip,
    /// which pictures are missing, and what the sound tracks do.
    pub(super) fn count(&mut self) {
        self.counted.written_bytes += self.reel.store.take_written_bytes();
        let memory = self.card.as_ref().and_then(|card| card.gpu.process_video_memory_mb());
        self.counted.card_memory_mb = memory.unwrap_or(0.0);
        let Some(camera) = self.camera.as_ref().filter(|_| self.is_rolling()) else { return };
        let missed = camera.pacer.missed_frames() + camera.skipped;
        let new = missed.saturating_sub(std::mem::replace(&mut self.missed_before, missed));
        if new > 0 {
            self.shared.vitals.frames_missed(new);
        }
        self.counted.late += new;
        self.is_late = self.lateness.add(u64::from(self.cfg.video.fps), new);
        self.lanes = self.sound.look();
    }

    /// What a save would hold of the game that is recorded now. The footage of the one
    /// before can still be saved until there is something of this one, but it is not its.
    fn ready_secs(&self) -> u32 {
        let is_older = self.session.is_some() && self.reel.store.begins_anew();
        if is_older { 0 } else { self.reel.store.ready_secs() }
    }

    /// Everything that is known now, for a sentence about it.
    pub(super) fn facts(&mut self) -> Facts {
        self.tell();
        self.shared.vitals.facts(true, self.cfg.buffer.replay_duration_secs, self.ready_secs())
    }

    fn known(&self) -> Known {
        let game = self.look.game.as_deref();
        let kept = self.kept.as_ref().filter(|_| self.session.is_none() && self.has_footage());
        Known {
            target_secs: Some(
                self.reel.store.room_for_secs().unwrap_or(self.cfg.buffer.replay_duration_secs),
            ),
            game: game.map(|game| game.name.clone()),
            desktop: game.is_none() && self.session.is_some(),
            closed_game: kept.and_then(|kept| Some(kept.session.subject.game()?.name.clone())),
            paused: self.pause.is_some_and(|pause| pause.is_told(game)),
            private_window: match &self.obstacle {
                Some(Obstacle::Private(app)) => Some(app.clone()),
                _ => None,
            },
            // What the screen said last. It is not asked while something else is in the way.
            locked: match &self.obstacle {
                None => self.is_locked,
                Some(obstacle) => *obstacle == Obstacle::Locked,
            },
            in_background: self.obstacle == Some(Obstacle::InBackground),
            in_a_window: self.obstacle == Some(Obstacle::InAWindow),
            recording_since: self.reel.store.recording().map(|recording| recording.since),
            failures: self.failures(),
            missing: self.missing(),
        }
    }

    /// Why nothing is recorded, or nothing can be saved.
    fn failures(&self) -> Vec<HealthProblem> {
        let mut failures = Vec::new();
        if self.obstacle.is_none() && !self.is_locked {
            let blind = self.camera.as_ref().filter(|camera| {
                self.is_blind && camera.saw_at.elapsed() >= NO_FRAME_IS_WRONG_AFTER
            });
            let shut_out = self.second_look.is_shut_out().then_some(NoPicture::ExclusiveAccess);
            let no_picture = blind.and_then(Camera::why_blind).cloned().or(shut_out);
            failures.extend(self.retry.trouble().cloned());
            failures.extend(no_picture.map(|why| why_not_recording(&anyhow::Error::msg(why))));
        }
        failures.truncate(1);
        failures.extend(self.folders.clips_away.as_ref().map(|away| {
            problem(CLIPS_FOLDER_AWAY, "", away, Some(HealthFix::ClipsFolder))
        }));
        failures
    }

    /// What is not in the recording, or not as it should be. The worst first.
    fn missing(&self) -> Vec<HealthProblem> {
        let mut missing: Vec<_> = self.recording_ended.iter().map(EndedByItself::told).collect();
        if self.camera.is_none() {
            return missing;
        }
        missing.extend(missing_sound(&self.lanes));
        let picture_settings = Some(HealthFix::PictureSettings);
        if self.only_the_game {
            let text = "The game's own window cannot be recorded. The whole screen is recorded \
                        instead, and only while the game is in front.";
            missing.push(problem("whole_screen", "", text, picture_settings));
        }
        if self.is_late {
            let text = "More than 1 in 100 pictures of the last minute came too late. A smaller \
                        picture or fewer frames per second help.";
            missing.push(problem("late_frames", "but not smooth", text, picture_settings));
        }
        if let Some(why) = self.reel.store.no_drive() {
            let text = format!("{why} The replay is kept in memory until the next game.");
            missing.push(problem("replay_in_memory", "", text, None));
        }
        if let Some(secs) = self.reel.store.room_for_secs() {
            let text = format!("There is only room for the last {}.", clock(secs));
            missing.push(problem("less_room", "", text, None));
        }
        missing
    }

    /// The program is told when something has changed that the light shows.
    pub(super) fn tell(&mut self) {
        let known = self.known();
        {
            let mut telemetry = self.shared.telemetry.write();
            // Whoever stops the recorder has the last word.
            if self.is_over() {
                return;
            }
            self.fill_in(&mut telemetry);
        }
        *self.shared.details.lock() = RecorderDetails {
            picture: self.camera.as_ref().map(Camera::describe).unwrap_or_default(),
            lanes: self.lanes.clone(),
            frames: self.counted.pictures,
            late_frames: self.counted.late,
            written_bytes: self.counted.written_bytes,
        };
        let has_changed = {
            let mut told = self.shared.vitals.known.lock();
            !self.is_over() && std::mem::replace(&mut *told, known.clone()) != known
        };
        if has_changed {
            self.shared.ui.notify(DaemonUiEvent::StatusChanged);
        }
    }

    fn fill_in(&self, telemetry: &mut DaemonTelemetry) {
        let is_rolling = self.is_rolling();
        telemetry.state = if self.pause.is_some_and(|pause| pause.is_told(self.look.game.as_deref())) {
            RecorderState::Paused
        } else if matches!(self.obstacle, Some(Obstacle::Private(_))) {
            RecorderState::PrivacyBlanked
        } else if is_rolling && self.is_recording() {
            RecorderState::ManualRecording
        } else if is_rolling {
            RecorderState::Buffering
        } else {
            RecorderState::Idle
        };
        // The desktop goes by the name of the program that shows it. A trial has none: the
        // page of the first start waits for the moment when a game is recorded instead.
        let subject = self.look.game.clone().map(Subject::Game);
        let desktop = self.session.as_ref().map(|session| session.subject.clone());
        let subject = subject.or(desktop.filter(|subject| matches!(subject, Subject::Desktop)));
        telemetry.active_game = subject.as_ref().map(|subject| subject.name().into());
        telemetry.active_game_exe = subject.as_ref().map(|subject| subject.exe().into());
        telemetry.active_game_path = subject.as_ref().and_then(|subject| subject.game()?.path.clone());

        let video = &self.cfg.video;
        (telemetry.capture_mode, telemetry.fps, telemetry.codec) = (video.capture_mode, video.fps, video.codec);
        telemetry.buffered_secs = self.ready_secs();
        telemetry.ring_disk_mb = self.reel.store.disk_mb();
        telemetry.dropped_gops = self.reel.store.lost_pieces();
        telemetry.dropped_frames = self.counted.late;
        telemetry.gpu_vram_mb = self.counted.card_memory_mb;
        telemetry.replay_enabled = true;

        let camera = self.camera.as_ref();
        (telemetry.width, telemetry.height) = camera.map_or((0, 0), Camera::size);
        let colours = camera.map_or(ColorSpaceEpoch::SdrRec709, Camera::colours);
        telemetry.is_hdr = colours.is_hdr();
        telemetry.sdr_white_level_nits = match colours {
            ColorSpaceEpoch::HdrRec2020Pq { sdr_white_level_nits, .. } => sdr_white_level_nits,
            ColorSpaceEpoch::SdrRec709 => 80.0,
        };
        telemetry.current_peak_nits = camera.map_or(0, |camera| camera.peak_nits);
        telemetry.gpu_shader_ms = camera.map_or(0.0, |camera| camera.convert_ms);
        telemetry.nvenc_encode_ms = camera.map_or(0.0, |camera| camera.encode_ms);
        telemetry.repeated_frames = camera.map_or(0, |camera| camera.repeated);

        let sounding = self.lanes.iter().filter(|lane| is_rolling && lane.recording);
        telemetry.active_audio_tracks = sounding.map(|lane| lane.name.clone()).collect();
        telemetry.audio_peak_db = if is_rolling { self.sound.peak_db() } else { -96.0 };
    }
}
