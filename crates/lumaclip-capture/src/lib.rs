pub mod cursor_overlay;
pub mod display;
pub mod dxgi_capture;
pub mod frame_grab;
pub mod gpu_pipeline;
mod light_meter;
pub mod pacer;
pub mod wgc_capture;

pub use display::{
    list_monitors, probe_system_hardware, query_monitor_color_epoch, resolve_monitor, DisplayInfo,
    HardwareCapabilities, MonitorCapabilityInfo, MonitorEntry, NvidiaAdapterInfo,
};
pub use dxgi_capture::{DxgiOutputCapturer, NoPicture, Picture};
pub use frame_grab::PendingFrameGrab;
pub use gpu_pipeline::{ColorConvertPipeline, ConvertedSurface, GpuDeviceContext};
pub use light_meter::LightSample;
pub use pacer::{qpc_now_us, slept_us, CfrFramePacer};
pub use wgc_capture::WgcWindowCapturer;

/// A number for a newly captured image, different from every number handed out before in
/// this process. Both capturers report one for the image they last handed out, so the
/// recorder can tell "the same image as last time" (and skip converting it again) even
/// right after one capturer was swapped for another.
pub(crate) fn next_frame_serial() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}
