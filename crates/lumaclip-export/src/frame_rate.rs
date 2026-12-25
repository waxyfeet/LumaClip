//! The frame rate that FFmpeg tells an encoder, and whether it is right.
//!
//! An encoder shares its bits out among as many pictures a second as it is told there are.
//! FFmpeg does not take the average of a clip for that, it guesses: it lays the times of the
//! first pictures over the frame rates in common use and takes the one they fit best. One
//! picture that came half a picture late makes 120 out of 60. When none fits, because the
//! recorder was a little too slow throughout, it takes the clock of the file: 90,000.
//!
//! Measured on an RTX 4080 that was asked for 8,000 kbit/s: told twice the rate it spends
//! 4,000, and told 90,000 it spends 30,000 in H.264, 1,400 in AV1 and 1,100 in HEVC.

use crate::mp4_index::Track;

/// How many pictures FFmpeg looks at.
const LOOKED_AT: usize = 99;
/// It never makes do with less than about this many.
const AT_LEAST: usize = 10;

/// What FFmpeg guesses the frame rate of a track from.
#[derive(Debug, Clone)]
pub(crate) struct Beginning {
    /// How long each of the first pictures lasts.
    ticks: Vec<u32>,
    ticks_per_sec: f64,
    /// Of the whole track, in pictures a second.
    average: f64,
}

impl Beginning {
    /// `times` is the table in the file: so many pictures that each last so many ticks.
    pub(crate) fn of(times: &[[u32; 2]], ticks_per_sec: f64) -> Self {
        let sum = |of: fn(&[u32; 2]) -> f64| times.iter().map(of).sum::<f64>();
        let one_by_one =
            times.iter().flat_map(|&[run, ticks]| std::iter::repeat_n(ticks, run as usize));
        Self {
            ticks: one_by_one.take(LOOKED_AT - 1).collect(),
            ticks_per_sec,
            average: sum(|&[run, _]| run as f64) * ticks_per_sec
                / sum(|&[run, ticks]| run as f64 * ticks as f64),
        }
    }

    /// The frame rates that FFmpeg can take the track to have. That is one, if the first
    /// pictures fit one in common use. If they do not, FFmpeg looks at them once more while it
    /// reads the file, and at how many then depends on what else it has to find out.
    ///
    /// This follows FFmpeg (`ff_rfps_add_frame`, `ff_rfps_calculate`, `av_guess_frame_rate`),
    /// and a test compares it with what FFmpeg says.
    pub(crate) fn guesses(&self) -> Vec<f64> {
        // A time that goes into all of them, unless it is as short as two milliseconds.
        let common = self.ticks.iter().skip(3).fold(0, |a, &b| common_divisor(a, b)) as f64;
        let mut guesses = if self.ticks.len() > 15 && common > (self.ticks_per_sec / 500.0).max(1.0) {
            vec![self.ticks_per_sec / common]
        } else {
            let fits = self.fits();
            match fits.last().copied().flatten() {
                Some(fps) => vec![fps],
                None => fits.into_iter().skip(AT_LEAST - 1).flatten().chain([self.ticks_per_sec]).collect(),
            }
        };
        for fps in &mut guesses {
            if self.average < 70.0 && *fps > 210.0 {
                *fps = self.average;
            }
        }
        guesses.sort_by(f64::total_cmp);
        guesses.dedup();
        guesses
    }

    /// The rate in common use that the first two pictures fit best, the first three, and so
    /// on. `None`: they fit none.
    fn fits(&self) -> Vec<Option<f64>> {
        let twelfths = (1..=360).map(|n| n as f64 / 12.0);
        let whole = (31..=60).chain([80, 120, 240]).map(f64::from);
        let of_television = [24.0, 30.0, 60.0, 12.0, 15.0, 48.0].map(|fps| fps * 1000.0 / 1001.0);
        let mut best = vec![(0.01, None); self.ticks.len()];
        for fps in twelfths.chain(whole).chain(of_television) {
            // How many pictures they are off the even ones: the sum, and that of the squares.
            // Half a picture off throughout is even as well.
            let mut off = [(0.0, 0.0); 2];
            let mut at = 0u64;
            for (n, (&ticks, best)) in (1..).zip(self.ticks.iter().zip(&mut best)) {
                at += ticks as u64;
                let secs = at as f64 / self.ticks_per_sec;
                for (half, (sum, squares)) in [0.0, 0.5].into_iter().zip(&mut off) {
                    let by = secs * fps - (secs * fps + half).round_ties_even() + half;
                    *sum += by;
                    *squares += by * by;
                }
                let spread = off.map(|(sum, squares)| squares / n as f64 - (sum / n as f64).powi(2));
                if n % 10 == 0 && spread.iter().all(|&spread| spread > 0.04) {
                    break;
                }
                // Not one that is much slower than the pictures come.
                if secs / n as f64 * fps < 0.8 {
                    continue;
                }
                for spread in spread {
                    if spread < best.0 && best.0 > 1e-9 {
                        *best = (spread, Some(fps));
                    }
                }
            }
        }
        best.into_iter().map(|(_, fps)| fps).collect()
    }
}

fn common_divisor(a: u32, b: u32) -> u32 {
    if b == 0 {
        a
    } else {
        common_divisor(b, a % b)
    }
}

/// Whether FFmpeg will tell an encoder the rate at which the pictures of the `kept` ranges
/// come, so nearly that the encoder comes out where it should. `slowed`: how much of the
/// recording's rate is left of it in slow motion.
pub(crate) fn is_right(video: &Track, kept: &[(f64, f64)], recorded_fps: u32, slowed: f64) -> bool {
    let come = [Some(recorded_fps as f64), video.usual_fps(kept)];
    video.beginning.guesses().into_iter().all(|guess| {
        come.iter().flatten().any(|fps| (guess / (fps * slowed) - 1.0).abs() < 0.05)
    })
}

/// The rate to state where it is not: the one the recorder was set to. A clip from elsewhere
/// has its average there instead, and if its pictures come faster than that most of the time,
/// that counts: at a lower rate some of them would have no place and be lost.
pub(crate) fn to_state(video: &Track, kept: &[(f64, f64)], recorded_fps: u32) -> f64 {
    let recorded = recorded_fps.max(1) as f64;
    video.usual_fps(kept).map_or(recorded, |usual| usual.max(recorded))
}

/// For an encode of the whole track in which every picture has to keep its time, so that no
/// other rate can be stated: what a ceiling is multiplied by to mean the same nevertheless.
/// That does nothing for a guess of 90,000, where there is no telling what an encoder does.
/// `recorded_fps` may be left out: then only what is in the file counts.
pub(crate) fn ceiling_factor(video: &Track, recorded_fps: Option<u32>) -> f64 {
    let whole = [(f64::NEG_INFINITY, f64::INFINITY)];
    let Some(usual) = video.usual_fps(&whole) else { return 1.0 };
    let recorded_fps = recorded_fps.unwrap_or(usual.round() as u32);
    let factor = match video.beginning.guesses()[..] {
        [guess] if !is_right(video, &whole, recorded_fps, 1.0) => guess / usual,
        _ => 1.0,
    };
    if factor < 5.0 { factor } else { 1.0 }
}
