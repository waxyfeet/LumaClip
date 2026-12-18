pub mod cursor_overlay;
pub mod display;
pub mod dxgi_capture;
pub mod frame_grab;
pub mod gpu_pipeline;
pub mod pacer;
pub mod wgc_capture;

pub use display::{
    probe_system_hardware, query_monitor_color_epoch, DisplayInfo, HardwareCapabilities,
    MonitorCapabilityInfo, NvidiaAdapterInfo,
};
pub use dxgi_capture::DxgiOutputCapturer;
pub use frame_grab::PendingFrameGrab;
pub use gpu_pipeline::{ColorConvertPipeline, ConvertedSurface, GpuDeviceContext};
pub use pacer::{qpc_now_us, CfrFramePacer};
pub use wgc_capture::WgcWindowCapturer;
