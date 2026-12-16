use anyhow::{Context, Result};
use std::sync::OnceLock;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
};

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

#[derive(Debug, Clone)]
struct RationalPacerSchedule {
    start_us: i64,
    fps: u32,
    frame_index: u64,
}

impl RationalPacerSchedule {
    fn new(start_us: i64, fps: u32) -> Self {
        Self {
            start_us,
            fps: fps.clamp(15, 240),
            frame_index: 1,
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

    fn advance_or_reanchor(&mut self, tick_ts: i64) {
        let current_target = self.current_target_us();
        let nominal_interval = (1_000_000 / self.fps as i64).max(1);
        if tick_ts - current_target > nominal_interval * 2 {
            // Large stall (sleep/alt-tab/mode switch) — re-anchor cleanly without burst catch-up
            self.start_us = tick_ts;
            self.frame_index = 1;
        } else {
            self.frame_index += 1;
        }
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
        Ok(Self {
            timer,
            schedule: RationalPacerSchedule::new(qpc_now_us(), fps),
        })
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
        self.schedule.advance_or_reanchor(tick_ts);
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
        sched.advance_or_reanchor(16_700);
        assert_eq!(sched.frame_index, 2);
        assert_eq!(sched.start_us, 0);

        // 500ms stall at frame 2 (target was 33333, tick is 533333)
        sched.advance_or_reanchor(533_333);
        assert_eq!(sched.start_us, 533_333);
        assert_eq!(sched.frame_index, 1);
        assert_eq!(sched.current_target_us(), 533_333 + 16_666);
    }
}
