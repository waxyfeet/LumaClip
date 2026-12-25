//! When the recorder tries again after something went wrong, and from when on pictures that
//! come late are worth a word.

use super::*;
use lumaclip_core::HealthProblem;
use std::collections::VecDeque;

/// The wait before each new try; the last one from then on.
const WAITS_SECS: [u64; 6] = [0, 2, 5, 15, 30, 60];
/// What goes wrong after so long with pictures is something new.
const GOOD_AGAIN_AFTER: Duration = Duration::from_secs(30);

/// What keeps the recorder from recording, and when it tries again. It does so as long as
/// there is something to record.
#[derive(Default)]
pub(super) struct Retry {
    failures: usize,
    next: Option<Instant>,
    why: Option<HealthProblem>,
    good_since: Option<Instant>,
}

impl Retry {
    pub(super) fn failed(&mut self, why: HealthProblem, now: Instant) {
        let was_good = self.good_since.take().map(|since| now.duration_since(since));
        if was_good.is_some_and(|time| time >= GOOD_AGAIN_AFTER) {
            self.failures = 0;
        }
        let wait = WAITS_SECS[self.failures.min(WAITS_SECS.len() - 1)];
        // Without its text: that can hold the name of a monitor.
        tracing::warn!("Not recording ({}). Next try in {wait} s.", why.code);
        self.failures += 1;
        self.next = Some(now + Duration::from_secs(wait));
        self.why = Some(why);
    }

    /// It is not a failure, but it cannot be done yet.
    pub(super) fn not_yet(&mut self, wait: Duration, now: Instant) {
        self.next = Some(now + wait);
    }

    /// A picture was recorded.
    pub(super) fn goes_well(&mut self) {
        if self.good_since.is_none() {
            (self.good_since, self.next, self.why) = (Some(Instant::now()), None, None);
        }
    }

    pub(super) fn wait(&self, now: Instant) -> Duration {
        self.next.map_or(Duration::ZERO, |next| next.saturating_duration_since(now))
    }

    /// For the light. The first try comes at once and mostly helps, so it is not told.
    pub(super) fn trouble(&self) -> Option<&HealthProblem> {
        self.why.as_ref().filter(|_| self.failures > 1)
    }
}

/// Enough to tell a computer that is too slow from one that was busy for a moment.
const ENOUGH_SECS: usize = 30;

/// How many pictures of the last minute came too late.
#[derive(Default)]
pub(super) struct Lateness {
    /// Of each second: the pictures that were due and those that are missing.
    seconds: VecDeque<(u64, u64)>,
    is_told: bool,
}

impl Lateness {
    /// One more second. Returns whether so many are missing that it shows: from 1 in 100 on,
    /// until it is less than half of that.
    pub(super) fn add(&mut self, due: u64, missing: u64) -> bool {
        self.seconds.push_back((due, missing));
        if self.seconds.len() > 60 {
            self.seconds.pop_front();
        }
        let sum = |of: fn(&(u64, u64)) -> u64| self.seconds.iter().map(of).sum::<u64>();
        let (due, missing) = (sum(|s| s.0), sum(|s| s.1));
        self.is_told = if self.is_told {
            missing * 200 >= due
        } else {
            self.seconds.len() >= ENOUGH_SECS && missing * 100 > due
        };
        self.is_told
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::problem;

    #[test]
    fn it_is_tried_again_at_once_and_then_less_and_less_often() {
        let start = Instant::now();
        let mut now = start;
        let mut retry = Retry::default();
        assert_eq!(retry.wait(now), Duration::ZERO);
        let waits: Vec<u64> = (0..8)
            .map(|_| {
                retry.failed(problem("card_lost", "", "The card is gone.", None), now);
                let wait = retry.wait(now);
                now += wait;
                assert_eq!(retry.wait(now), Duration::ZERO);
                wait.as_secs()
            })
            .collect();
        assert_eq!(waits, [0, 2, 5, 15, 30, 60, 60, 60]);
        assert_eq!(retry.trouble().unwrap().code, "card_lost");
    }

    #[test]
    fn the_light_stays_red_until_there_are_pictures() {
        let gone = || problem("card_lost", "", "The card is gone.", None);
        let mut retry = Retry::default();
        let now = Instant::now();
        retry.failed(gone(), now);
        // It mostly works at once: no reason to flash red.
        assert!(retry.trouble().is_none());
        retry.failed(gone(), now);
        assert!(retry.trouble().is_some());
        retry.goes_well();
        assert!(retry.trouble().is_none());

        // Pictures for a moment are no new beginning, but half a minute of them is.
        retry.failed(gone(), Instant::now());
        assert!(retry.trouble().is_some() && retry.wait(Instant::now()) > Duration::from_secs(4));
        retry.goes_well();
        let later = Instant::now() + GOOD_AGAIN_AFTER;
        retry.failed(gone(), later);
        assert!(retry.trouble().is_none() && retry.wait(later).is_zero());
    }

    #[test]
    fn late_pictures_are_told_when_they_show() {
        let mut lateness = Lateness::default();
        // A bad moment at the start says nothing yet.
        assert!((0..ENOUGH_SECS - 1).all(|_| !lateness.add(60, 6)));
        assert!(lateness.add(60, 6));
        // It stays until it has really got better.
        let still_told = (0..200).take_while(|_| lateness.add(60, 0)).count();
        assert!((50..60).contains(&still_told), "{still_told}");

        let mut lateness = Lateness::default();
        assert!((0..120).all(|n| !lateness.add(60, u64::from(n % 2 == 0))), "just under 1 in 100");
    }
}
