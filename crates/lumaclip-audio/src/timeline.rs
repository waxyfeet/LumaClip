//! Where sound belongs in time. Numbers and samples only, no devices.
//!
//! All lanes share one time line: samples at 48 kHz on the clock that also stamps the
//! pictures ([`lumaclip_capture::qpc_now_us`]). Sample `n` is heard `n / 48 000` seconds after
//! that clock's zero. So sound and picture cannot drift apart, however long a recording is,
//! and a lane that was closed for a while finds its place again by looking at the clock.

/// Samples of each channel in a second.
pub(crate) const RATE: i64 = 48_000;
/// Samples of each channel in an AAC frame.
pub(crate) const FRAME: i64 = 1024;
/// A lane hands out what is older than this (80 ms). Sound that arrives later than that finds
/// silence in its place.
pub(crate) const HOLD: i64 = RATE * 80 / 1000;
/// Up to this long (1 s) a track is filled with silence while there is nothing to hear. A
/// longer stretch that nobody filled is left out: the PC slept, or the lane was closed.
const LONG_BREAK: i64 = RATE;

/// The sample that is heard at `time_us`.
pub(crate) fn sample_at(time_us: i64) -> i64 {
    // 48 000 / 1 000 000
    time_us * 6 / 125
}

/// When a frame starts and how long it lasts, in microseconds.
pub(crate) fn frame_times_us(frame: i64) -> (i64, i64) {
    // 1024 / 48 000 s are 21 333 and a third. Counted from the frame's number every time, so
    // the third never adds up.
    let start_us = |frame: i64| frame * 64_000 / 3;
    (start_us(frame), start_us(frame + 1) - start_us(frame))
}

/// Where a run of sound goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Place {
    /// The sample of the time line at which it starts.
    pub at: i64,
    /// So many of its first samples are left out.
    pub skip: usize,
    /// So many samples are added by playing it that much slower; taken out, if negative.
    pub stretch: i64,
}

/// Keeps the sound of one source in step with the time line.
///
/// A device counts its samples with a crystal of its own, which runs a little fast or slow
/// against the PC's clock: 50 millionths are usual, and that is 180 ms in an hour. When a run
/// of sound arrives, all that is certain is that it was heard before now, and how long before
/// changes by 10 ms and more from one run to the next. But the shortest delay in a second is
/// close to the real one. The samples are kept in step with that: here and there one is added
/// or taken out, spread over the sound around it ([`stretch`]) so that it cannot be heard.
#[derive(Default)]
pub(crate) struct SourceClock {
    /// Where the next sample goes. `None` before the first one.
    next: Option<i64>,
    /// The shortest delay in the second that is being measured, and how much of it is over.
    shortest: Option<i64>,
    measured: i64,
    /// By how many samples the source is behind the time line, as far as that is known and not
    /// made up yet. Negative: it is ahead.
    behind: f64,
    /// The part of a sample that is due but not added yet.
    due: f64,
    /// Samples still to be left out.
    cut: i64,
}

impl SourceClock {
    /// Up to this many samples (2 ms) out of step nothing is done: the sound passes untouched.
    const LEAVE: f64 = 96.0;
    /// Out of step by more than this (5 ms), a quiet moment is used to put it right at once.
    const STEP: f64 = 240.0;
    /// How long it takes to make up for most of a difference: 4 s.
    const CATCH_UP: f64 = 4.0 * RATE as f64;
    /// The most a sound is stretched: a fifteenth of a semitone.
    const FASTEST: f64 = 1.0 / 256.0;

    /// The place of the next `len` samples, the last of which had arrived when the time line
    /// was at `now`. `quiet`: there is nothing to hear in them.
    pub fn place(&mut self, len: usize, now: i64, quiet: bool) -> Place {
        let len = len as i64;
        let Some(next) = self.next.filter(|&next| now - (next + len) <= HOLD) else {
            // The first sound of the source, or the first after a break. The lane has silence
            // up to here, so this goes where the clock says.
            *self = Self {
                next: Some(now),
                ..Self::default()
            };
            return Place {
                at: now - len,
                skip: 0,
                stretch: 0,
            };
        };

        let delay = now - (next + len);
        self.shortest = Some(self.shortest.map_or(delay, |shortest| shortest.min(delay)));
        self.measured += len;
        if self.measured >= RATE {
            self.behind = self.shortest.take().unwrap_or(0) as f64;
            self.measured = 0;
        }

        let mut place = Place {
            at: next,
            skip: 0,
            stretch: 0,
        };
        if delay < -HOLD {
            // More sound than time has passed: it was held up somewhere, silence took its
            // place, and now it comes all at once.
            self.behind = delay as f64;
            self.cut = -delay;
        } else if quiet && self.behind < -Self::STEP {
            self.cut = -self.behind as i64;
        }
        let made_up = if self.cut > 0 {
            let skip = self.cut.min(len);
            self.cut -= skip;
            place.skip = skip as usize;
            -skip
        } else if quiet && self.behind > Self::STEP {
            place.at += self.behind as i64;
            self.behind as i64
        } else {
            place.stretch = self.glide(len);
            place.stretch
        };
        self.behind -= made_up as f64;
        self.shortest = self.shortest.map(|shortest| shortest - made_up);
        self.next = Some(next + len + made_up);
        place
    }

    /// How many samples to add to the next `len` to get back into step within a few seconds.
    fn glide(&mut self, len: i64) -> i64 {
        let excess = (self.behind.abs() - Self::LEAVE).max(0.0).copysign(self.behind);
        let share = (excess / Self::CATCH_UP).clamp(-Self::FASTEST, Self::FASTEST);
        self.due += share * len as f64;
        let whole = self.due.trunc();
        self.due -= whole;
        whole as i64
    }
}

/// Makes a run of stereo sound `by` samples longer (shorter, if negative) by reading it a
/// little slower (faster) from beginning to end. Its first sample stays as it is, and so does
/// the step to the run that follows.
pub(crate) fn stretch(pcm: &[i16], by: i64, out: &mut Vec<i16>) {
    out.clear();
    let len = pcm.len() / 2;
    let wanted = (len as i64 + by).max(0) as usize;
    if len == 0 {
        return;
    }
    let at = |i: i64, side: usize| pcm[i.clamp(0, len as i64 - 1) as usize * 2 + side] as f32;
    for n in 0..wanted {
        let position = n as f64 * len as f64 / wanted as f64;
        let (i, f) = (position as i64, position.fract() as f32);
        for side in 0..2 {
            // A cubic curve through the two samples on each side: unlike a straight line it
            // does not dull the treble.
            let (a, b, c, d) = (at(i - 1, side), at(i, side), at(i + 1, side), at(i + 2, side));
            let v = b
                + 0.5 * f * (c - a + f * (2.0 * a - 5.0 * b + 4.0 * c - d + f * (3.0 * (b - c) + d - a)));
            out.push(v.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16);
        }
    }
}

/// The sound of a lane that has its place and is not handed out yet. Where several sources can
/// be heard at the same time they are added up; where there is none, there is silence.
pub(crate) struct Mix {
    /// The frame that is handed out next.
    frame: i64,
    /// From the start of that frame on, left and right in turn.
    held: Vec<i32>,
    out: Vec<i16>,
}

impl Mix {
    pub fn starting_at(now: i64) -> Self {
        Self {
            frame: now.div_euclid(FRAME),
            held: Vec::new(),
            out: Vec::with_capacity(2 * FRAME as usize),
        }
    }

    /// Puts stereo sound in its place. What belongs to a frame that is gone came too late.
    pub fn add(&mut self, at: i64, pcm: &[i16], hand_out: &mut impl FnMut(i64, &[i16])) {
        if at - (self.frame * FRAME + self.held.len() as i64 / 2) > LONG_BREAK {
            self.hand_out_rest(hand_out);
            self.frame = at.div_euclid(FRAME);
        }
        let offset = (at - self.frame * FRAME) * 2;
        let pcm = &pcm[pcm.len().min((-offset).max(0) as usize)..];
        let from = offset.max(0) as usize;
        if pcm.is_empty() {
            return;
        }
        if self.held.len() < from + pcm.len() {
            self.held.resize(from + pcm.len(), 0);
        }
        for (sum, &sample) in self.held[from..].iter_mut().zip(pcm) {
            *sum += sample as i32;
        }
    }

    /// Hands out all frames that end before `until`: their numbers and their stereo sound.
    pub fn hand_out_until(&mut self, until: i64, hand_out: &mut impl FnMut(i64, &[i16])) {
        let target = until.div_euclid(FRAME);
        while self.frame < target {
            if self.held.is_empty() && (target - self.frame) * FRAME > LONG_BREAK {
                // Whole frames are left out, so the track stays on the same grid.
                self.frame = target;
                return;
            }
            self.hand_out_one(hand_out);
        }
    }

    /// Hands out everything there is, however new. The last frame ends with silence.
    pub fn hand_out_rest(&mut self, hand_out: &mut impl FnMut(i64, &[i16])) {
        while !self.held.is_empty() {
            self.hand_out_one(hand_out);
        }
    }

    fn hand_out_one(&mut self, hand_out: &mut impl FnMut(i64, &[i16])) {
        let size = 2 * FRAME as usize;
        let sound = self.held.drain(..self.held.len().min(size));
        self.out.clear();
        self.out
            .extend(sound.map(|sum| sum.clamp(i16::MIN as i32, i16::MAX as i32) as i16));
        self.out.resize(size, 0);
        hand_out(self.frame, &self.out);
        self.frame += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_follow_each_other_without_gap_or_overlap() {
        // Far from zero, as on a PC that has been running for a month.
        let first = sample_at(30 * 86_400 * 1_000_000) / FRAME;
        let mut expected_us = frame_times_us(first).0;
        let mut total_us = 0;
        // 3000 frames of 1024 samples are exactly 64 seconds.
        for frame in first..first + 3000 {
            let (start_us, length_us) = frame_times_us(frame);
            assert_eq!(start_us, expected_us);
            assert!(length_us == 21_333 || length_us == 21_334, "{length_us}");
            expected_us += length_us;
            total_us += length_us;
        }
        assert!((total_us - 64_000_000).abs() <= 1, "{total_us}");
        assert_eq!(sample_at(1_000_000), 48_000);
    }

    /// A cheap source of numbers that look random and are the same in every run.
    struct Dice(u64);
    impl Dice {
        fn up_to(&mut self, limit: f64) -> f64 {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (self.0 >> 40) as f64 / (1u64 << 24) as f64 * limit
        }
    }

    /// A device that delivers packets of 10 ms by its own clock, `ppm` millionths faster than
    /// the PC's, and a lane that looks every 20 ms, or up to `uneven_secs` later.
    struct Simulation {
        ppm: f64,
        uneven_secs: f64,
        packets_taken: i64,
        now_secs: f64,
        dice: Dice,
        clock: SourceClock,
    }

    impl Simulation {
        /// The device's sound is there 3 ms after it was heard.
        const LATENCY_SECS: f64 = 0.003;

        /// The lane sleeps as long as Windows usually makes it: 20 to 31 ms.
        fn new(ppm: f64) -> Self {
            Self {
                ppm,
                uneven_secs: 0.011,
                packets_taken: 0,
                now_secs: 0.0,
                dice: Dice(1),
                clock: SourceClock::default(),
            }
        }

        /// The next look at the device: the number of its first new sample, how many there
        /// are, and the place they got.
        fn look(&mut self, quiet: bool) -> (i64, i64, Place) {
            loop {
                self.now_secs += 0.020 + self.dice.up_to(self.uneven_secs);
                let device_secs = (self.now_secs - Self::LATENCY_SECS) * (1.0 + self.ppm / 1e6);
                let packets = (device_secs * 100.0).floor().max(0.0) as i64;
                let new = packets - self.packets_taken;
                if new == 0 {
                    continue;
                }
                let first = self.packets_taken * 480;
                self.packets_taken = packets;
                let now = (self.now_secs * RATE as f64) as i64;
                return (first, new * 480, self.clock.place(new as usize * 480, now, quiet));
            }
        }

        /// Where on the time line the device's sample `n` was really heard.
        fn heard_at(&self, n: i64) -> f64 {
            n as f64 / (1.0 + self.ppm / 1e6)
        }
    }

    #[test]
    fn sound_stays_in_step_with_the_picture_for_an_hour_without_a_hole() {
        // The last two look at the device at the same pace as it delivers. What they see of
        // the delay creeps up to the length of a packet (10 ms) and falls back, over and over.
        for (ppm, uneven_secs, latest_ms) in [
            (0.0, 0.011, 8.0),
            (100.0, 0.011, 8.0),
            (-100.0, 0.011, 8.0),
            (35.0, 0.011, 8.0),
            (-300.0, 0.011, 8.0),
            (100.0, 0.0, 16.0),
            (-100.0, 0.0, 16.0),
        ] {
            let mut sim = Simulation::new(ppm);
            sim.uneven_secs = uneven_secs;
            let mut end = None;
            let mut changed = 0i64;
            let (mut earliest, mut latest) = (f64::MAX, f64::MIN);
            while sim.now_secs < 3600.0 {
                let (first, len, place) = sim.look(false);
                // Every run follows the one before it, and nothing is left out.
                if let Some(end) = end {
                    assert_eq!(place.at, end, "{ppm} ppm: a hole after {} s", sim.now_secs);
                }
                assert_eq!(place.skip, 0);
                assert!(place.stretch.abs() * 200 < len, "{ppm} ppm: {place:?} of {len}");
                end = Some(place.at + len + place.stretch);
                changed += place.stretch;
                // The first seconds bring the source into step.
                if sim.now_secs > 30.0 {
                    let late_ms = (place.at as f64 - sim.heard_at(first)) / 48.0;
                    earliest = earliest.min(late_ms);
                    latest = latest.max(late_ms);
                }
            }
            // Late by the 3 ms the device needs and a little more, and it stays there.
            assert!(earliest > -1.0 && latest < latest_ms, "{ppm} ppm: {earliest} to {latest} ms late");
            // A device that runs fast has delivered that many samples too many in an hour.
            let expected = -ppm / 1e6 * 3600.0 * RATE as f64;
            assert!((changed as f64 - expected).abs() < 600.0, "{ppm} ppm: {changed}, not {expected}");
        }
    }

    #[test]
    fn a_device_in_step_is_left_alone() {
        let mut sim = Simulation::new(0.0);
        while sim.now_secs < 10.0 {
            sim.look(false);
        }
        while sim.now_secs < 600.0 {
            let (_, _, place) = sim.look(false);
            assert_eq!((place.skip, place.stretch), (0, 0), "after {} s", sim.now_secs);
        }
    }

    #[test]
    fn after_a_break_the_sound_goes_where_the_clock_says() {
        let mut clock = SourceClock::default();
        assert_eq!(clock.place(480, 100_000, false).at, 99_520);
        assert_eq!(clock.place(480, 100_480, false).at, 100_000);
        // 40 ms late: the PC was busy. It follows what came before it.
        assert_eq!(clock.place(480, 102_880, false).at, 100_480);
        // Nothing for half a second, then sound again.
        assert_eq!(clock.place(480, 126_880, false).at, 126_400);
        // Eight hours of sleep are no different.
        let morning = 126_880 + 8 * 3600 * RATE;
        let place = clock.place(960, morning, false);
        assert_eq!(place, Place { at: morning - 960, skip: 0, stretch: 0 });
        // A lane that was held up for 300 ms finds all of it in the device's buffer.
        assert_eq!(clock.place(14_400, morning + 14_400, false).at, morning);
    }

    #[test]
    fn sound_that_was_held_up_does_not_push_the_rest_back() {
        let mut clock = SourceClock::default();
        clock.place(480, 10_480, false);
        // The device is stuck for 200 ms and then delivers a packet...
        let mut now = 20_080;
        assert_eq!(clock.place(480, now, false).at, now - 480);
        // ... and the 200 ms it owed, in one go. Their time is over.
        let place = clock.place(9_120, now, false);
        assert_eq!(place, Place { at: now, skip: 9_120, stretch: 0 });
        // From then on it is in step again: the next sound follows without a hole.
        for _ in 0..10 {
            now += 480;
            let place = clock.place(480, now, false);
            assert_eq!(place, Place { at: now - 480, skip: 0, stretch: 0 });
        }
    }

    #[test]
    fn a_quiet_moment_is_used_to_get_back_into_step() {
        for (offset, quiet) in [(1_920, true), (-1_920, true), (1_920, false), (-1_920, false)] {
            let mut clock = SourceClock::default();
            let mut now = 48_000;
            clock.place(480, now, false);
            // From here on the sound arrives 40 ms later than before, or earlier.
            now += offset;
            // The first second is loud: that is where the difference is measured.
            for n in 0..200 {
                now += 480;
                clock.place(480, now, quiet && n >= 100);
            }
            let left = now - clock.next.unwrap();
            if quiet {
                assert!(left.abs() <= 1, "{offset}: still {left} samples out of step");
            } else {
                // Loud sound is never cut: it glides, and that takes its time.
                assert!(left.abs() > 1_000 && left.abs() < 1_920, "{offset}: {left}");
            }
        }
    }

    /// Two channels of a tone, `amplitude` high.
    fn tone(from: i64, len: usize, period: f64, amplitude: f64) -> Vec<i16> {
        (from..from + len as i64)
            .flat_map(|n| {
                let v = (amplitude * (std::f64::consts::TAU * n as f64 / period).sin()).round() as i16;
                [v, -v]
            })
            .collect()
    }

    #[test]
    fn a_tone_stays_a_tone_while_its_clock_is_corrected() {
        // Ten times worse than a real device, for a minute, so that much has to be corrected.
        for ppm in [1000.0, -1000.0] {
            let mut sim = Simulation::new(ppm);
            let mut mix = Mix::starting_at(0);
            let mut track: Vec<i16> = Vec::new();
            let (mut stretched, mut corrections) = (Vec::new(), 0);
            while sim.now_secs < 60.0 {
                let (first, len, place) = sim.look(false);
                let pcm = tone(first, len as usize, 48.0, 8_000.0);
                stretch(&pcm[place.skip * 2..], place.stretch, &mut stretched);
                assert_eq!(stretched.len() as i64, (len + place.stretch) * 2);
                corrections += (place.stretch != 0) as i32;
                let mut keep = |frame: i64, pcm: &[i16]| {
                    assert_eq!(frame * FRAME, track.len() as i64 / 2);
                    track.extend_from_slice(pcm);
                };
                mix.add(place.at, &stretched, &mut keep);
                mix.hand_out_until((sim.now_secs * RATE as f64) as i64 - HOLD, &mut keep);
            }
            assert!(corrections > 1_000, "{corrections}");
            // The first 100 ms may begin with silence. After that: no hole, no step. At this
            // height one sample of the tone is never further than 1047 from the next.
            let track = &track[9_600..];
            assert!(track.len() > 2 * 59 * 48_000);
            let widest = track.chunks_exact(2).zip(track[2..].chunks_exact(2));
            let widest = widest.map(|(a, b)| (a[0] as i32 - b[0] as i32).abs()).max().unwrap();
            assert!(widest < 1_060, "{ppm} ppm: a step of {widest}");
            for (n, block) in track.chunks_exact(960).enumerate() {
                let loudest = block.iter().map(|s| s.unsigned_abs()).max().unwrap();
                assert!((7_950..=8_010).contains(&loudest), "{ppm} ppm: {loudest} in block {n}");
            }
        }
    }

    #[test]
    fn stretching_keeps_the_treble() {
        // 10 kHz, one sample more or less in 10 ms: the level stays within 1 dB throughout.
        let pcm = tone(0, 480, 4.8, 10_000.0);
        let mut out = Vec::new();
        for by in [1, -1, 2] {
            stretch(&pcm, by, &mut out);
            assert_eq!(out.len() as i64, (480 + by) * 2);
            assert_eq!(out[..2], pcm[..2]);
            let level = |pcm: &[i16]| {
                (pcm.iter().map(|&s| s as f64 * s as f64).sum::<f64>() / pcm.len() as f64).sqrt()
            };
            for block in out.chunks_exact(96) {
                let db = 20.0 * (level(block) / level(&pcm)).log10();
                assert!(db.abs() < 1.0, "{by}: {db} dB");
            }
        }
        stretch(&[], 1, &mut out);
        assert!(out.is_empty());
        stretch(&[5, 6], -1, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn several_voices_are_added_up() {
        let mut mix = Mix::starting_at(0);
        let mut frames: Vec<(i64, Vec<i16>)> = Vec::new();
        let mut keep = |frame: i64, pcm: &[i16]| frames.push((frame, pcm.to_vec()));
        mix.add(0, &[1_000; 2 * 1500], &mut keep);
        mix.add(1024, &[200; 2 * 1024], &mut keep);
        // Two loud ones at once: as loud as it gets, not wrapped around.
        mix.add(2048, &[30_000; 2 * 1024], &mut keep);
        mix.add(2048, &[30_000; 2 * 512], &mut keep);
        mix.hand_out_until(3 * FRAME, &mut keep);
        assert_eq!(frames.iter().map(|f| f.0).collect::<Vec<_>>(), [0, 1, 2]);
        assert!(frames[0].1.iter().all(|&s| s == 1_000));
        assert!(frames[1].1[..2 * 476].iter().all(|&s| s == 1_200));
        assert!(frames[1].1[2 * 476..].iter().all(|&s| s == 200));
        assert!(frames[2].1[..2 * 512].iter().all(|&s| s == i16::MAX));
        assert!(frames[2].1[2 * 512..].iter().all(|&s| s == 30_000));
    }

    #[test]
    fn a_track_without_sound_is_filled_with_silence() {
        let mut mix = Mix::starting_at(500);
        let mut frames = Vec::new();
        for turn in 1..=20 {
            mix.hand_out_until(500 + turn * 4_800, &mut |frame, pcm: &[i16]| {
                assert!(pcm.len() == 2048 && pcm.iter().all(|&s| s == 0));
                frames.push(frame);
            });
        }
        // Two seconds: every frame is there, once and in order.
        assert_eq!(frames, (0..94).collect::<Vec<_>>());
    }

    #[test]
    fn a_night_of_sleep_is_left_out_and_not_worked_through() {
        let night = 8 * 3600 * RATE;
        // Nothing arrives after the sleep, or sound does before the lane has looked at the time.
        for sound_first in [false, true] {
            let mut mix = Mix::starting_at(0);
            let mut frames = Vec::new();
            let mut keep = |frame: i64, pcm: &[i16]| frames.push((frame, pcm[0]));
            mix.add(0, &[7; 2 * 1500], &mut keep);
            if sound_first {
                mix.add(night, &[9; 2 * 1024], &mut keep);
            }
            mix.hand_out_until(night + 2 * FRAME, &mut keep);
            // What was heard before is all there, and then it goes on in the morning.
            assert_eq!(frames[..2], [(0, 7), (1, 7)]);
            assert!(frames[2..].iter().all(|f| f.0 >= night / FRAME), "{frames:?}");
            assert!(frames.len() <= 4, "{} frames", frames.len());
            assert!(mix.held.len() < 48_000);
        }
    }

    #[test]
    fn sound_that_comes_too_late_does_not_land_somewhere_else() {
        let mut mix = Mix::starting_at(0);
        let mut frames = Vec::new();
        let mut keep = |_: i64, pcm: &[i16]| frames.push(pcm.to_vec());
        mix.hand_out_until(FRAME, &mut keep);
        // The first 1000 samples of this belong to the frame that is gone.
        let pcm: Vec<i16> = (0..1_500).flat_map(|n| [n, n]).collect();
        mix.add(24, &pcm, &mut keep);
        mix.add(0, &[99; 2 * 100], &mut keep);
        mix.hand_out_rest(&mut keep);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[1][..2], [1_000, 1_000]);
        assert_eq!(frames[1][2 * 499..2 * 501], [1_499, 1_499, 0, 0]);
    }
}
