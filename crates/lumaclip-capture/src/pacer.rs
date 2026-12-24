use anyhow::{Context, Result};
use std::sync::OnceLock;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
};
use windows::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTimePrecise;

/// Monotonic QPC clock in microseconds shared across video capture and all 4 audio tracks
/// so audio/video timestamps never drift out of sync.
pub fn qpc_now_us() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    let freq = *FREQ.get_or_init(|| unsafe {
        let mut f = 0i64;
        let _ = QueryPerformanceFrequency(&mut f);
        f.max(1)
    });
    unsafe {
        let mut now = 0i64;
        let _ = QueryPerformanceCounter(&mut now);
        ((now as i128 * 1_000_000) / freq as i128) as i64
    }
}

/// [`qpc_now_us`] less a clock that stands still while the computer sleeps: it grows by the
/// time slept and by nothing else.
pub fn slept_us() -> i64 {
    qpc_now_us() - (unsafe { QueryUnbiasedInterruptTimePrecise() } / 10) as i64
}

#[derive(Debug, Clone)]
struct RationalPacerSchedule {
    start_us: i64,
    fps: u32,
    frame_index: u64,
    /// The time lost in stalls. Kept as a time and not as a number of frames: every stall
    /// also loses a part of a frame, and those add up.
    missed_us: i64,
    /// [`slept_us`] when the schedule last began.
    slept_us: i64,
    /// No frame has come yet: what passes until then was not wanted.
    fresh: bool,
}

impl RationalPacerSchedule {
    fn new(start_us: i64, fps: u32) -> Self {
        Self {
            start_us,
            fps: fps.clamp(15, 240),
            frame_index: 1,
            missed_us: 0,
            slept_us: 0,
            fresh: true,
        }
    }

    #[inline]
    fn target_us(&self, idx: u64) -> i64 {
        self.start_us + ((idx as i128 * 1_000_000) / self.fps as i128) as i64
    }

    #[inline]
    fn current_target_us(&self) -> i64 {
        self.target_us(self.frame_index)
    }

    #[inline]
    fn nominal_duration_us(&self) -> i64 {
        self.target_us(self.frame_index + 1) - self.target_us(self.frame_index)
    }

    /// `slept_us` is asked only after a stall.
    fn advance_or_reanchor(&mut self, tick_ts: i64, slept_us: impl FnOnce() -> i64) {
        let late_us = tick_ts - self.current_target_us();
        let nominal_interval = (1_000_000 / self.fps as i64).max(1);
        if late_us > nominal_interval * 2 {
            // Large stall (sleep/alt-tab/mode switch) — re-anchor cleanly without burst catch-up
            let slept = slept_us();
            if !self.fresh {
                self.missed_us += (late_us - (slept - self.slept_us)).max(0);
            }
            self.slept_us = slept;
            self.start_us = tick_ts;
            self.frame_index = 1;
        } else {
            self.frame_index += 1;
        }
        self.fresh = false;
    }

    fn missed_frames(&self) -> u64 {
        (self.missed_us * self.fps as i64 / 1_000_000) as u64
    }
}

/// High-resolution Constant Frame Rate (CFR) pacer that eliminates G-Sync/VRR micro-judder
/// without burning CPU in a spin-loop.
pub struct CfrFramePacer {
    timer: HANDLE,
    schedule: RationalPacerSchedule,
}

impl CfrFramePacer {
    pub fn new(fps: u32) -> Result<Self> {
        let fps = fps.clamp(15, 240);
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .context("Failed to create high-resolution Windows waitable timer")?
        };
        let mut schedule = RationalPacerSchedule::new(qpc_now_us(), fps);
        schedule.slept_us = slept_us();
        Ok(Self { timer, schedule })
    }

    /// Frame times since the start that passed without a frame because the caller came too
    /// late for them. Not among them: the time before the first frame and after a
    /// [`reset`](Self::reset), and the time the computer slept.
    pub fn missed_frames(&self) -> u64 {
        self.schedule.missed_frames()
    }

    /// No frames are wanted until the next [`wait_next_frame`](Self::wait_next_frame), so
    /// none are missed.
    pub fn reset(&mut self) {
        self.schedule.fresh = true;
    }

    /// Exact rational target timestamp (in microseconds) for a given frame index.
    pub fn target_us(&self, idx: u64) -> i64 {
        self.schedule.target_us(idx)
    }

    /// Exact rational duration of the current frame `(target_us(idx + 1) - target_us(idx))`.
    pub fn nominal_duration_us(&self) -> i64 {
        self.schedule.nominal_duration_us()
    }

    /// Waits cleanly until the next CFR frame boundary and returns the frame's exact QPC timestamp (us).
    pub fn wait_next_frame(&mut self) -> i64 {
        let target = self.schedule.current_target_us();
        let now = qpc_now_us();
        let remaining_us = target - now;

        if remaining_us > 250 {
            // Negative relative 100ns units for SetWaitableTimer
            let due_time = -(remaining_us * 10);
            let timeout_ms = ((remaining_us / 1000) + 100).clamp(10, 1000) as u32;
            unsafe {
                if SetWaitableTimer(self.timer, &due_time, 0, None, None, false).is_ok() {
                    let _ = WaitForSingleObject(self.timer, timeout_ms);
                } else {
                    tracing::warn!("SetWaitableTimer failed; skipping timer wait for this frame");
                }
            }
        }

        let tick_ts = qpc_now_us();
        self.schedule.advance_or_reanchor(tick_ts, slept_us);
        tick_ts
    }
}

impl Drop for CfrFramePacer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.timer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rational_60fps_and_120fps_average_have_zero_drift() {
        let sched60 = RationalPacerSchedule::new(1_000_000, 60);
        let mut sum60 = 0i64;
        for idx in 0..600u64 {
            let dur = sched60.target_us(idx + 1) - sched60.target_us(idx);
            assert!(dur == 16_666 || dur == 16_667, "unexpected 60fps dur {dur}");
            sum60 += dur;
        }
        assert_eq!(sum60, 10_000_000);

        let sched120 = RationalPacerSchedule::new(1_000_000, 120);
        let mut sum120 = 0i64;
        for idx in 0..1200u64 {
            let dur = sched120.target_us(idx + 1) - sched120.target_us(idx);
            assert!(dur == 8_333 || dur == 8_334, "unexpected 120fps dur {dur}");
            sum120 += dur;
        }
        assert_eq!(sum120, 10_000_000);
    }

    #[test]
    fn rational_pacer_reanchors_cleanly_on_large_stall() {
        let mut sched = RationalPacerSchedule::new(0, 60);
        // Normal frame tick near target_us(1) = 16666
        sched.advance_or_reanchor(16_700, || 0);
        assert_eq!(sched.frame_index, 2);
        assert_eq!(sched.start_us, 0);

        // 500ms stall at frame 2 (target was 33333, tick is 533333)
        sched.advance_or_reanchor(533_333, || 0);
        assert_eq!(sched.start_us, 533_333);
        assert_eq!(sched.frame_index, 1);
        assert_eq!(sched.current_target_us(), 533_333 + 16_666);
    }

    #[test]
    fn every_frame_time_is_either_a_frame_or_a_missed_one() {
        // Work that takes longer than a frame, so that the recorder falls behind again and
        // again, for a minute.
        for (fps, work_us) in [(120, 10_000), (60, 17_000), (60, 50_000), (30, 200_000)] {
            let mut sched = RationalPacerSchedule::new(0, fps);
            let (mut tick, mut frames) = (sched.current_target_us(), 1i64);
            sched.advance_or_reanchor(tick, || 0);
            while tick < 60_000_000 {
                tick = (tick + work_us).max(sched.current_target_us());
                sched.advance_or_reanchor(tick, || 0);
                frames += 1;
            }
            let due = (tick * fps as i64 + 500_000) / 1_000_000;
            let counted = frames + sched.missed_frames() as i64;
            // Up to two frames late is not missed yet.
            assert!((0..=3).contains(&(due - counted)), "{fps} fps: {due} due, {counted} counted");
        }
        // Work that is done in time misses nothing, also when a frame now and then is late
        // by less than the two frames the pacer catches up with.
        let mut sched = RationalPacerSchedule::new(0, 60);
        for frame in 0..600 {
            let late_us = if frame % 50 == 0 { 30_000 } else { 100 };
            sched.advance_or_reanchor(sched.current_target_us() + late_us, || 0);
        }
        assert_eq!(sched.missed_frames(), 0);
    }

    #[test]
    fn time_in_which_no_frames_were_wanted_is_not_missed() {
        // Getting ready takes a while; nobody waits for a frame yet.
        let mut sched = RationalPacerSchedule::new(0, 60);
        sched.advance_or_reanchor(700_000, || 0);
        assert_eq!(sched.missed_frames(), 0);

        // A pause of a minute that was announced, then a stall of half a second.
        sched.fresh = true;
        sched.advance_or_reanchor(60_700_000, || 0);
        assert_eq!(sched.missed_frames(), 0);
        sched.advance_or_reanchor(60_716_667 + 500_000, || 0);
        assert_eq!(sched.missed_frames(), 30);

        // A night in which the computer slept, and the second it took to get going again.
        let night = 8 * 3_600 * 1_000_000;
        sched.advance_or_reanchor(sched.current_target_us() + night + 1_000_000, || night);
        assert_eq!(sched.missed_frames(), 90);
    }

    #[test]
    fn a_stall_of_the_thread_is_counted_by_the_real_clocks() {
        let mut pacer = CfrFramePacer::new(100).expect("a waitable timer");
        std::thread::sleep(std::time::Duration::from_millis(60));
        pacer.wait_next_frame();
        assert_eq!(pacer.missed_frames(), 0, "nothing was wanted before the first frame");
        std::thread::sleep(std::time::Duration::from_millis(100));
        pacer.wait_next_frame();
        let missed = pacer.missed_frames();
        assert!(missed >= 8, "{missed} of about 9 frames counted");
        pacer.reset();
        std::thread::sleep(std::time::Duration::from_millis(60));
        pacer.wait_next_frame();
        assert_eq!(pacer.missed_frames(), missed);
    }
}
