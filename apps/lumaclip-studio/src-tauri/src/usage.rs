//! What LumaClip itself takes from the computer. Asked for only while somebody looks at it.

use parking_lot::Mutex;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter3, IDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

/// How much of all processors together this process has used since the last question, as
/// Task Manager counts it. The first question has no answer yet.
pub(crate) fn processor_percent() -> Option<f32> {
    static LAST: Mutex<Option<(Instant, Duration)>> = Mutex::new(None);
    let now = (Instant::now(), processor_time()?);
    let before = LAST.lock().replace(now)?;
    let processors = std::thread::available_parallelism().map_or(1, |n| n.get());
    percent(now.1.saturating_sub(before.1), now.0 - before.0, processors)
}

fn percent(used: Duration, passed: Duration, processors: usize) -> Option<f32> {
    // Longer: nobody has looked in the meantime, and the average over that time would pass
    // for what is used now.
    let is_recent = (0.1..=10.0).contains(&passed.as_secs_f32());
    is_recent.then(|| used.as_secs_f32() / passed.as_secs_f32() / processors as f32 * 100.0)
}

/// Processor time of this process since it started.
fn processor_time() -> Option<Duration> {
    let [mut started, mut ended, mut kernel, mut user] = [FILETIME::default(); 4];
    unsafe {
        GetProcessTimes(GetCurrentProcess(), &mut started, &mut ended, &mut kernel, &mut user).ok()?;
    }
    let tenths_of_us = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Some(Duration::from_nanos((tenths_of_us(kernel) + tenths_of_us(user)) * 100))
}

/// Video memory this process holds, on all graphics cards together, in MiB.
pub(crate) fn video_memory_mb() -> Option<f32> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut held = None;
        let mut card = 0;
        while let Ok(adapter) = factory.EnumAdapters1(card) {
            card += 1;
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            let asked = adapter
                .cast::<IDXGIAdapter3>()
                .and_then(|a| a.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info));
            if asked.is_ok() {
                held = Some(held.unwrap_or(0) + info.CurrentUsage);
            }
        }
        held.map(|bytes| bytes as f32 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processor_use_is_counted_over_all_processors_and_only_for_the_last_moment() {
        let second = Duration::from_secs(1);
        assert_eq!(percent(second, second, 1), Some(100.0));
        assert_eq!(percent(second, second, 16), Some(6.25));
        assert_eq!(percent(Duration::ZERO, second, 8), Some(0.0));
        assert_eq!(percent(second, 3600 * second, 8), None, "nobody has looked for an hour");
        assert_eq!(percent(second, Duration::from_millis(3), 8), None, "too short to be measured");
    }

    #[test]
    fn work_done_here_is_in_the_processor_time() {
        let before = processor_time().unwrap();
        let start = Instant::now();
        let mut sum = 0u64;
        while start.elapsed() < Duration::from_millis(60) {
            sum = std::hint::black_box(sum.wrapping_mul(31).wrapping_add(7));
        }
        assert!(processor_time().unwrap() > before);
    }
}
