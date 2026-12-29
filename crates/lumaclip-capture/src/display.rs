use anyhow::{anyhow, Context, Result};
use lumaclip_core::{ColorSpaceEpoch, MasteringDisplayMetadata};
use serde::{Deserialize, Serialize};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
    DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, HWND};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIFactory4, IDXGIOutput6,
    DXGI_ADAPTER_DESC1, DXGI_OUTPUT_DESC1,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromWindow, DEVMODEW, ENUM_CURRENT_SETTINGS,
    HMONITOR, MONITORINFOEXW, MONITOR_DEFAULTTOPRIMARY,
};

pub const NVIDIA_VENDOR_ID: u32 = 0x10DE;

#[derive(Debug, Clone)]
pub struct NvidiaAdapterInfo {
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub dedicated_vram_mb: u64,
}

#[derive(Debug, Clone)]
pub struct DisplayInfo {
    pub monitor_index: u32,
    pub device_name: String,
    pub width: u32,
    pub height: u32,
    pub color_epoch: ColorSpaceEpoch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorCapabilityInfo {
    pub monitor_index: u32,
    pub device_name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub is_hdr: bool,
    pub max_luminance_nits: f32,
    pub sdr_white_level_nits: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareCapabilities {
    pub gpu_name: String,
    pub dedicated_vram_mb: u64,
    #[serde(default)]
    pub total_ram_bytes: u64,
    pub is_rtx_40_plus: bool,
    pub supports_av1_10bit: bool,
    pub supports_hevc_10bit: bool,
    pub supports_split_frame: bool,
    pub monitors: Vec<MonitorCapabilityInfo>,
}

fn query_total_ram_bytes() -> u64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok() {
        status.ullTotalPhys
    } else {
        0
    }
}

/// Probes the NVIDIA DXGI adapter, RTX 40-series+ capabilities, and all connected monitors.
pub fn probe_system_hardware() -> Result<HardwareCapabilities> {
    let (adapter, adapter_info) = find_nvidia_adapter()?;
    let (is_rtx_40_plus, supports_av1_10bit, supports_hevc_10bit, supports_split_frame) =
        detect_rtx_capabilities(&adapter_info);

    let mut monitors = Vec::new();
    let mut idx = 0u32;
    unsafe {
        while let Ok(output) = adapter.EnumOutputs(idx) {
            if let Ok(out6) = output.cast::<IDXGIOutput6>() {
                if let Ok(desc) = out6.GetDesc1() {
                    let device_name = utf16_to_string(&desc.DeviceName);
                    let width =
                        (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left).unsigned_abs();
                    let height =
                        (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top).unsigned_abs();
                    let refresh_hz = query_monitor_refresh_hz(&desc.DeviceName).unwrap_or(60);
                    let color_epoch = desc_to_color_epoch(&desc, &device_name);
                    let (is_hdr, max_luminance_nits, sdr_white_level_nits) = match color_epoch {
                        ColorSpaceEpoch::HdrRec2020Pq {
                            mastering_display,
                            sdr_white_level_nits,
                        } => (true, mastering_display.max_luminance_nits, sdr_white_level_nits),
                        ColorSpaceEpoch::SdrRec709 => (false, 80.0, 80.0),
                    };
                    monitors.push(MonitorCapabilityInfo {
                        monitor_index: idx,
                        device_name,
                        width,
                        height,
                        refresh_hz,
                        is_hdr,
                        max_luminance_nits,
                        sdr_white_level_nits,
                    });
                }
            }
            idx += 1;
        }
    }

    Ok(HardwareCapabilities {
        gpu_name: adapter_info.name,
        dedicated_vram_mb: adapter_info.dedicated_vram_mb,
        total_ram_bytes: query_total_ram_bytes(),
        is_rtx_40_plus,
        supports_av1_10bit,
        supports_hevc_10bit,
        supports_split_frame,
        monitors,
    })
}

/// A monitor as Settings shows it and as the settings file keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorEntry {
    /// Stays the same when monitors are plugged in, unplugged or put in another order.
    pub id: String,
    /// Its place in the list right now: what [`crate::DxgiOutputCapturer::new`] takes.
    pub index: u32,
    /// "DELL AW3423DW". Two of the same model are numbered from left to right.
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub hz: u32,
    pub hdr: bool,
    pub primary: bool,
}

/// The monitors that can be recorded in Full Monitor mode.
pub fn list_monitors() -> Result<Vec<MonitorEntry>> {
    let (adapter, _) = find_nvidia_adapter()?;
    let connected = connected_monitors();
    let mut found = Vec::new();
    for (index, _, desc) in outputs(&adapter) {
        let gdi_name = utf16_to_string(&desc.DeviceName);
        let area = desc.DesktopCoordinates;
        for monitor in connected.iter().filter(|m| m.shows(&gdi_name)) {
            let entry = MonitorEntry {
                id: monitor.id.clone(),
                index,
                name: monitor.name.clone(),
                width: (area.right - area.left).unsigned_abs(),
                height: (area.bottom - area.top).unsigned_abs(),
                hz: query_monitor_refresh_hz(&desc.DeviceName).unwrap_or(60),
                hdr: desc_to_color_epoch(&desc, &gdi_name).is_hdr(),
                // The desktop's coordinates begin at the primary monitor.
                primary: (area.left, area.top) == (0, 0),
            };
            found.push(((area.left, area.top), entry));
        }
    }
    Ok(number_equal_names(found))
}

/// The place of the monitor the user chose. `id` decides when there is one; `index` is what
/// settings from before monitors had an id hold. `None`: that monitor is not connected.
pub fn resolve_monitor(id: Option<&str>, index: u32) -> Option<u32> {
    let (adapter, _) = find_nvidia_adapter().ok()?;
    match id {
        Some(id) => {
            let connected = connected_monitors();
            let monitor = connected.iter().find(|m| m.id.eq_ignore_ascii_case(id))?;
            output_showing(&adapter, monitor).map(|(idx, _)| idx)
        }
        None => outputs(&adapter).map(|(idx, ..)| idx).find(|idx| *idx == index),
    }
}

/// Numbers monitors of the same name from left to right, as they stand on the desktop.
fn number_equal_names(mut found: Vec<((i32, i32), MonitorEntry)>) -> Vec<MonitorEntry> {
    found.sort_by(|a, b| (a.0, &a.1.id).cmp(&(b.0, &b.1.id)));
    let names: Vec<String> = found.iter().map(|(_, m)| m.name.clone()).collect();
    for (i, (_, monitor)) in found.iter_mut().enumerate() {
        if names.iter().filter(|name| **name == names[i]).count() > 1 {
            let nth = names[..=i].iter().filter(|name| **name == names[i]).count();
            monitor.name = format!("{} ({nth})", names[i]);
        }
    }
    found.sort_by_key(|(_, m)| m.index);
    found.into_iter().map(|(_, m)| m).collect()
}

/// A monitor that is connected and switched on.
#[derive(Debug, Clone)]
pub(crate) struct ConnectedMonitor {
    /// Windows' path of the device. It names the model and the socket, not the place in any
    /// list, so it is the same after a restart and after unplugging and plugging in again.
    /// (In another socket the monitor gets another one.)
    pub id: String,
    pub name: String,
    /// The picture it shows, by the name DXGI gives its outputs (`\\.\DISPLAY1`). Monitors
    /// that mirror each other show the same one.
    gdi_name: String,
}

impl ConnectedMonitor {
    pub fn shows(&self, gdi_name: &str) -> bool {
        self.gdi_name.eq_ignore_ascii_case(gdi_name)
    }
}

pub(crate) fn connected_monitors() -> Vec<ConnectedMonitor> {
    active_display_paths()
        .iter()
        .filter_map(|path| {
            let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            target.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            target.header.adapterId = path.targetInfo.adapterId;
            target.header.id = path.targetInfo.id;
            if unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } != 0 {
                return None;
            }
            Some(ConnectedMonitor {
                id: utf16_to_string(&target.monitorDevicePath),
                name: monitor_name(
                    &utf16_to_string(&target.monitorFriendlyDeviceName),
                    target.outputTechnology,
                ),
                gdi_name: source_gdi_name(path)?,
            })
        })
        .collect()
}

/// The model, when the monitor tells it. The screen of a laptop usually does not.
fn monitor_name(model: &str, connection: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY) -> String {
    let built_in = [
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS,
    ]
    .contains(&connection);
    match model.trim() {
        "" if built_in => "Built-in display".into(),
        "" => "Monitor".into(),
        model => model.into(),
    }
}

/// The outputs of an adapter with their place in the list.
fn outputs(
    adapter: &IDXGIAdapter1,
) -> impl Iterator<Item = (u32, IDXGIOutput6, DXGI_OUTPUT_DESC1)> + '_ {
    (0u32..)
        .map_while(|idx| Some((idx, unsafe { adapter.EnumOutputs(idx) }.ok()?)))
        .filter_map(|(idx, output)| {
            let output6 = output.cast::<IDXGIOutput6>().ok()?;
            let desc = unsafe { output6.GetDesc1() }.ok()?;
            Some((idx, output6, desc))
        })
}

/// The output whose picture the monitor shows, and its place in the list.
pub(crate) fn output_showing(
    adapter: &IDXGIAdapter1,
    monitor: &ConnectedMonitor,
) -> Option<(u32, IDXGIOutput6)> {
    outputs(adapter)
        .find(|(_, _, desc)| monitor.shows(&utf16_to_string(&desc.DeviceName)))
        .map(|(idx, output6, _)| (idx, output6))
}

fn detect_rtx_capabilities(info: &NvidiaAdapterInfo) -> (bool, bool, bool, bool) {
    let lower = info.name.to_ascii_lowercase();
    let is_ada_or_newer_id = (0x2600..=0x2FFF).contains(&info.device_id);
    // "Quadro RTX 4000/5000/6000" are 2018 Turing cards with no AV1 encoder; their names
    // contain "rtx 40" / "rtx 50" / "rtx 60". Ada workstation cards dropped "Quadro".
    let name_says_40_plus = !lower.contains("quadro")
        && (lower.contains("rtx 40")
            || lower.contains("rtx 50")
            || lower.contains("rtx 60")
            || lower.contains("rtx pro")
            || lower.contains("ada")
            || lower.contains("l40"));
    let is_rtx_40_plus = name_says_40_plus || is_ada_or_newer_id;

    let supports_av1_10bit = is_rtx_40_plus;
    let supports_hevc_10bit = info.vendor_id == NVIDIA_VENDOR_ID;
    let is_dual_nvenc_model = lower.contains("4070 ti")
        || lower.contains("4080")
        || lower.contains("4090")
        || lower.contains("5070 ti")
        || lower.contains("5080")
        || lower.contains("5090")
        || lower.contains("rtx 4500")
        || (is_rtx_40_plus && (lower.contains("rtx 5000") || lower.contains("rtx 6000")))
        || lower.contains("l40")
        || (is_rtx_40_plus
            && info.dedicated_vram_mb >= 15_000
            && !lower.contains("4060")
            && !lower.contains("4070")
            && !lower.contains("5060"));

    (
        is_rtx_40_plus,
        supports_av1_10bit,
        supports_hevc_10bit,
        is_rtx_40_plus && is_dual_nvenc_model,
    )
}

fn query_monitor_refresh_hz(device_name_utf16: &[u16]) -> Option<u32> {
    unsafe {
        let mut devmode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if EnumDisplaySettingsW(
            PCWSTR(device_name_utf16.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut devmode,
        )
        .as_bool()
            && devmode.dmDisplayFrequency > 1
        {
            Some(devmode.dmDisplayFrequency)
        } else {
            None
        }
    }
}

/// Finds the primary NVIDIA GPU adapter.
pub fn find_nvidia_adapter() -> Result<(IDXGIAdapter1, NvidiaAdapterInfo)> {
    unsafe {
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1().context("Failed to create DXGI 1.1 factory")?;
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            let desc: DXGI_ADAPTER_DESC1 = adapter.GetDesc1()?;
            if desc.VendorId == NVIDIA_VENDOR_ID {
                let name = utf16_to_string(&desc.Description);
                let info = NvidiaAdapterInfo {
                    name,
                    vendor_id: desc.VendorId,
                    device_id: desc.DeviceId,
                    dedicated_vram_mb: (desc.DedicatedVideoMemory as u64) / (1024 * 1024),
                };
                return Ok((adapter, info));
            }
            idx += 1;
        }
        Err(anyhow!(
            "No NVIDIA graphics card was found. LumaClip records with the video encoder of a GeForce RTX card."
        ))
    }
}

/// Returns `true` if the `IDXGIFactory1` backing `adapter` is still current (no display mode / HDR toggle).
pub fn is_adapter_factory_current(adapter: &IDXGIAdapter1) -> bool {
    unsafe {
        adapter
            .GetParent::<IDXGIFactory1>()
            .map(|f| f.IsCurrent().as_bool())
            .unwrap_or(false)
    }
}

/// Whether what an output says about itself still holds. Any change of the displays ends that.
pub(crate) fn is_output_current(output6: &IDXGIOutput6) -> bool {
    unsafe { output6.GetParent::<IDXGIAdapter1>() }
        .is_ok_and(|adapter| is_adapter_factory_current(&adapter))
}

/// The same adapter from a factory that knows the displays as they are now.
pub(crate) fn refresh_adapter_if_stale(adapter: &IDXGIAdapter1) -> Result<IDXGIAdapter1> {
    if is_adapter_factory_current(adapter) {
        return Ok(adapter.clone());
    }
    unsafe {
        let factory: IDXGIFactory4 = all_adapters_factory()?.cast()?;
        factory
            .EnumAdapterByLuid(adapter.GetDesc1()?.AdapterLuid)
            // Not as the cause: "not found" further up means a monitor.
            .map_err(|e| anyhow!("The NVIDIA graphics card is no longer there ({e})"))
    }
}

/// Resolves an `IDXGIOutput6` by monitor index on the given adapter (refreshing if DXGI factory is stale).
pub fn get_output6_by_index(adapter: &IDXGIAdapter1, monitor_index: u32) -> Result<IDXGIOutput6> {
    let active_adapter = refresh_adapter_if_stale(adapter)?;
    unsafe {
        let output = active_adapter
            .EnumOutputs(monitor_index)
            .with_context(|| format!("Monitor index {monitor_index} not found on NVIDIA adapter"))?;
        output
            .cast::<IDXGIOutput6>()
            .context("Output does not support IDXGIOutput6 (Windows 10 1803+ required)")
    }
}

/// Resolves the `IDXGIOutput6` currently displaying a given window handle (for WGC HDR detection).
///
/// The monitor is looked for on the NVIDIA adapter first and then on every other adapter:
/// on laptops without a display mux, and on desktops with the monitor plugged into the
/// motherboard, the panel belongs to the integrated GPU and the NVIDIA adapter has no outputs
/// at all. Those displays used to be reported as SDR whatever their real state. There is no
/// fallback to "output 0": that could be a different monitor with a different HDR state.
pub fn get_output6_for_window(adapter: &IDXGIAdapter1, hwnd: HWND) -> Result<IDXGIOutput6> {
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
        if let Ok(active_adapter) = refresh_adapter_if_stale(adapter) {
            if let Some(out6) = find_output_for_monitor(&active_adapter, hmon) {
                return Ok(out6);
            }
        }
        let factory = all_adapters_factory()?;
        let mut idx = 0u32;
        while let Ok(other) = factory.EnumAdapters1(idx) {
            if let Some(out6) = find_output_for_monitor(&other, hmon) {
                return Ok(out6);
            }
            idx += 1;
        }
        Err(anyhow!("No display output found for the window's monitor"))
    }
}

thread_local! {
    /// Factory used to look at the displays after they have changed (the one the device was
    /// made with knows only the old ones) and at adapters other than the NVIDIA one. The
    /// capture thread asks for the monitor's colour state twice a second; creating a factory
    /// each time would be wasteful, so it is kept until DXGI reports it stale (display or
    /// adapter change).
    static ALL_ADAPTERS_FACTORY: std::cell::RefCell<Option<IDXGIFactory1>> =
        const { std::cell::RefCell::new(None) };
}

unsafe fn all_adapters_factory() -> Result<IDXGIFactory1> {
    ALL_ADAPTERS_FACTORY.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some(factory) = slot.as_ref() {
            if factory.IsCurrent().as_bool() {
                return Ok(factory.clone());
            }
        }
        let fresh: IDXGIFactory1 =
            CreateDXGIFactory1().context("Failed to create DXGI 1.1 factory")?;
        *slot = Some(fresh.clone());
        Ok(fresh)
    })
}

unsafe fn find_output_for_monitor(adapter: &IDXGIAdapter1, hmon: HMONITOR) -> Option<IDXGIOutput6> {
    let mut idx = 0u32;
    while let Ok(output) = adapter.EnumOutputs(idx) {
        if let Ok(out6) = output.cast::<IDXGIOutput6>() {
            if out6.GetDesc1().is_ok_and(|desc| desc.Monitor == hmon) {
                return Some(out6);
            }
        }
        idx += 1;
    }
    None
}

/// Queries live `ColorSpaceEpoch` (SDR Rec.709 vs HDR Rec.2020 PQ + real monitor primaries & nits
/// + Windows SDR content brightness slider) for a DXGI output.
pub fn query_output_info(output6: &IDXGIOutput6, monitor_index: u32) -> Result<DisplayInfo> {
    unsafe {
        let desc: DXGI_OUTPUT_DESC1 = output6.GetDesc1()?;
        let device_name = utf16_to_string(&desc.DeviceName);
        let width = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left).unsigned_abs();
        let height = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top).unsigned_abs();
        let color_epoch = desc_to_color_epoch(&desc, &device_name);

        Ok(DisplayInfo {
            monitor_index,
            device_name,
            width,
            height,
            color_epoch,
        })
    }
}

/// Convenience helper: queries the current `ColorSpaceEpoch` for a specific monitor handle.
pub fn query_monitor_color_epoch(adapter: &IDXGIAdapter1, hwnd: HWND) -> Result<ColorSpaceEpoch> {
    let out6 = get_output6_for_window(adapter, hwnd)?;
    Ok(query_output_info(&out6, 0)?.color_epoch)
}

fn is_valid_cie_xy(xy: [f32; 2]) -> bool {
    xy[0].is_finite()
        && xy[1].is_finite()
        && xy[0] > 0.01
        && xy[0] <= 1.0
        && xy[1] > 0.01
        && xy[1] <= 1.0
}

/// Windows 11 24H2+ `DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO_2` (`type = 15`).
/// Distinguishes SDR (`0`), Automatic Color Management / WCG (`1`), and HDR (`2`) so ACM-managed
/// SDR displays using `DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709` do not false-trigger HDR capture.
const DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO_2_TYPE: DISPLAYCONFIG_DEVICE_INFO_TYPE =
    DISPLAYCONFIG_DEVICE_INFO_TYPE(15);
const ADVANCED_COLOR_MODE_HDR: u32 = 2;

#[repr(C)]
#[derive(Default)]
struct DisplayConfigGetAdvancedColorInfo2 {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    value: u32,
    color_encoding: i32,
    bits_per_color_channel: u32,
    active_color_mode: u32,
}

fn resolve_hdr_active(os_hdr_active: Option<bool>, dxgi_color_space_is_hdr: bool) -> bool {
    match os_hdr_active {
        Some(active) => active,
        None => dxgi_color_space_is_hdr,
    }
}

fn desc_to_color_epoch(desc: &DXGI_OUTPUT_DESC1, device_name: &str) -> ColorSpaceEpoch {
    let dxgi_hdr = desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
        || desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709;
    let (os_hdr_active, sdr_white_opt) = query_display_color_state(device_name);

    if resolve_hdr_active(os_hdr_active, dxgi_hdr) {
        let mut md = MasteringDisplayMetadata {
            red_primary: desc.RedPrimary,
            green_primary: desc.GreenPrimary,
            blue_primary: desc.BluePrimary,
            white_point: desc.WhitePoint,
            max_luminance_nits: desc.MaxLuminance,
            min_luminance_nits: desc.MinLuminance,
        };
        // Sanity clamp if a monitor reports broken EDID zeros/NaNs
        if !md.max_luminance_nits.is_finite() || md.max_luminance_nits < 100.0 {
            md.max_luminance_nits = 1000.0;
        }
        if !md.min_luminance_nits.is_finite()
            || md.min_luminance_nits <= 0.0
            || md.min_luminance_nits > 5.0
        {
            md.min_luminance_nits = 0.005;
        }
        if !is_valid_cie_xy(md.red_primary)
            || !is_valid_cie_xy(md.green_primary)
            || !is_valid_cie_xy(md.blue_primary)
            || !is_valid_cie_xy(md.white_point)
        {
            let def = MasteringDisplayMetadata::default();
            md.red_primary = def.red_primary;
            md.green_primary = def.green_primary;
            md.blue_primary = def.blue_primary;
            md.white_point = def.white_point;
        }
        let sdr_white_level_nits = sdr_white_opt.unwrap_or(240.0);
        ColorSpaceEpoch::HdrRec2020Pq {
            mastering_display: md,
            sdr_white_level_nits,
        }
    } else {
        ColorSpaceEpoch::SdrRec709
    }
}

/// The pictures Windows puts out right now, each with the monitor it goes to.
fn active_display_paths() -> Vec<DISPLAYCONFIG_PATH_INFO> {
    // The displays can change between the two calls; the room asked for is too small then.
    for _ in 0..3 {
        let (mut path_count, mut mode_count) = (0u32, 0u32);
        unsafe {
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
                .is_err()
            {
                break;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
            let result = QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            );
            if result.is_ok() {
                paths.truncate(path_count as usize);
                return paths;
            }
            if result != ERROR_INSUFFICIENT_BUFFER {
                break;
            }
        }
    }
    Vec::new()
}

fn source_gdi_name(path: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
    src_name.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
    src_name.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
    src_name.header.adapterId = path.sourceInfo.adapterId;
    src_name.header.id = path.sourceInfo.id;
    (unsafe { DisplayConfigGetDeviceInfo(&mut src_name.header) } == 0)
        .then(|| utf16_to_string(&src_name.viewGdiDeviceName))
}

/// Queries `(os_hdr_active, sdr_white_level_nits)` for a GDI display name (e.g., `\\.\DISPLAY1`).
/// `os_hdr_active` uses `DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO_2` when available (Win11 24H2+),
/// returning `None` on earlier OS builds so callers fall back to `DXGI_OUTPUT_DESC1::ColorSpace`.
pub fn query_display_color_state(gdi_device_name: &str) -> (Option<bool>, Option<f32>) {
    if gdi_device_name.is_empty() {
        return (None, None);
    }
    unsafe {
        for path in active_display_paths() {
            if !source_gdi_name(&path).is_some_and(|name| name.eq_ignore_ascii_case(gdi_device_name)) {
                continue;
            }

            let mut color_info2 = DisplayConfigGetAdvancedColorInfo2::default();
            color_info2.header.r#type = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO_2_TYPE;
            color_info2.header.size =
                std::mem::size_of::<DisplayConfigGetAdvancedColorInfo2>() as u32;
            color_info2.header.adapterId = path.targetInfo.adapterId;
            color_info2.header.id = path.targetInfo.id;

            let os_hdr_active = if DisplayConfigGetDeviceInfo(&mut color_info2.header) == 0 {
                Some(color_info2.active_color_mode == ADVANCED_COLOR_MODE_HDR)
            } else {
                None
            };

            let mut sdr_white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
            sdr_white.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL;
            sdr_white.header.size = std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32;
            sdr_white.header.adapterId = path.targetInfo.adapterId;
            sdr_white.header.id = path.targetInfo.id;

            let sdr_white_nits =
                if DisplayConfigGetDeviceInfo(&mut sdr_white.header) == 0 && sdr_white.SDRWhiteLevel > 0
                {
                    Some((sdr_white.SDRWhiteLevel as f32) * 80.0 / 1000.0)
                } else {
                    None
                };

            return (os_hdr_active, sdr_white_nits);
        }
        (None, None)
    }
}

/// Queries Windows Settings -> HDR -> "SDR content brightness" in nits for a given GDI device name
/// (e.g., `\\.\DISPLAY1`). Windows reports `SDRWhiteLevel` where `1000 == 80 nits`.
pub fn query_sdr_white_level_nits(gdi_device_name: &str) -> Option<f32> {
    query_display_color_state(gdi_device_name).1
}

pub fn monitor_gdi_name(hmon: HMONITOR) -> Option<String> {
    unsafe {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _).as_bool() {
            Some(utf16_to_string(&info.szDevice))
        } else {
            None
        }
    }
}

fn utf16_to_string(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;

    fn caps(name: &str, device_id: u32, vram_mb: u64) -> (bool, bool, bool, bool) {
        detect_rtx_capabilities(&NvidiaAdapterInfo {
            name: name.to_string(),
            vendor_id: NVIDIA_VENDOR_ID,
            device_id,
            dedicated_vram_mb: vram_mb,
        })
    }

    #[test]
    fn turing_quadro_rtx_cards_are_not_reported_as_av1_capable() {
        // 2018 Turing workstation cards: no AV1 encoder, one NVENC.
        for (name, id) in [
            ("NVIDIA Quadro RTX 4000", 0x1EB1),
            ("NVIDIA Quadro RTX 5000", 0x1EB0),
            ("NVIDIA Quadro RTX 6000", 0x1E30),
        ] {
            let (rtx40, av1, _hevc, split) = caps(name, id, 16_000);
            assert!(!rtx40 && !av1 && !split, "{name}");
        }
        // The cards the name test is meant for still qualify.
        assert!(caps("NVIDIA GeForce RTX 4070", 0x2786, 12_000).1);
        assert!(caps("NVIDIA GeForce RTX 5090", 0x2B85, 32_000).1);
        assert!(caps("NVIDIA RTX 5000 Ada Generation", 0x26B2, 32_000).3);
        // An Ada-or-newer device id qualifies whatever the name says.
        assert!(caps("NVIDIA Quadro Something", 0x26B1, 48_000).1);
    }

    #[test]
    fn av1_is_offered_on_the_cards_that_have_it_and_on_no_other() {
        // Names and ids of the desktop and workstation cards as NVIDIA's driver lists them;
        // a laptop card has the id range of the chip it is made with.
        for (name, id) in [
            ("NVIDIA GeForce RTX 4060", 0x2882),
            ("NVIDIA GeForce RTX 5050", 0x2D83),
            ("NVIDIA GeForce RTX 5060", 0x2F06),
            ("NVIDIA GeForce RTX 4050 Laptop GPU", 0x28A1),
            ("NVIDIA GeForce RTX 4090 Laptop GPU", 0x2717),
            ("NVIDIA GeForce RTX 5090 Laptop GPU", 0x2C18),
            ("NVIDIA RTX 2000 Ada Generation", 0x28B0),
            ("NVIDIA RTX 500 Ada Generation Laptop GPU", 0x28BA),
            ("NVIDIA RTX 4000 SFF Ada Generation", 0x27B0),
            ("NVIDIA RTX PRO 2000 Blackwell", 0x2D30),
            ("NVIDIA RTX PRO 6000 Blackwell Workstation Edition", 0x2BB1),
        ] {
            assert!(caps(name, id, 8_000).1, "{name}");
        }
        for (name, id) in [
            ("NVIDIA GeForce RTX 3050", 0x2582),
            ("NVIDIA GeForce RTX 3060", 0x2504),
            ("NVIDIA GeForce RTX 3080 Ti Laptop GPU", 0x2420),
            ("NVIDIA GeForce RTX 2050", 0x25AD),
            ("NVIDIA RTX A400", 0x25B2),
            ("NVIDIA RTX A4000", 0x24B0),
            ("NVIDIA RTX A6000", 0x2230),
            ("NVIDIA T1000", 0x1FF0),
        ] {
            assert!(!caps(name, id, 8_000).1, "{name}");
        }
    }

    #[test]
    fn monitors_of_the_same_model_are_numbered_from_left_to_right() {
        let entry = |index: u32, name: &str, id: &str| MonitorEntry {
            id: id.into(),
            index,
            name: name.into(),
            width: 2560,
            height: 1440,
            hz: 144,
            hdr: false,
            primary: index == 0,
        };
        let names = |found| -> Vec<String> {
            number_equal_names(found).into_iter().map(|m| m.name).collect()
        };
        // The primary one comes first in the list and stands in the middle.
        assert_eq!(
            names(vec![
                ((0, 0), entry(0, "DELL U2720Q", "b")),
                ((2560, 0), entry(1, "DELL U2720Q", "a")),
                ((-1920, 0), entry(2, "DELL U2720Q", "c")),
                ((5120, 0), entry(3, "VG27AQL1A", "d")),
            ]),
            ["DELL U2720Q (2)", "DELL U2720Q (3)", "DELL U2720Q (1)", "VG27AQL1A"]
        );
        // Two that mirror each other stand in the same place and still differ.
        assert_eq!(
            names(vec![((0, 0), entry(0, "TV", "b")), ((0, 0), entry(0, "TV", "a"))]),
            ["TV (1)", "TV (2)"]
        );
    }

    #[test]
    fn a_monitor_that_does_not_tell_its_model_still_has_a_name() {
        let hdmi = DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY(5);
        assert_eq!(monitor_name("DELL AW3423DW", hdmi), "DELL AW3423DW");
        assert_eq!(monitor_name(" ", hdmi), "Monitor");
        for built_in in [i32::MIN, 11, 6] {
            let connection = DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY(built_in);
            assert_eq!(monitor_name("", connection), "Built-in display");
        }
    }

    /// Reads the displays of this computer; skips itself where the NVIDIA card has none.
    #[test]
    fn a_monitor_is_found_again_by_its_id() {
        let monitors = match list_monitors() {
            Ok(monitors) if !monitors.is_empty() => monitors,
            _ => return eprintln!("skipping: no monitor on an NVIDIA card"),
        };
        for m in &monitors {
            assert!(!m.name.is_empty() && m.id.len() > 10 && m.width > 0 && m.height > 0, "{m:?}");
            // The place in the settings is wrong on purpose: the id decides.
            assert_eq!(resolve_monitor(Some(&m.id), 99), Some(m.index));
            assert_eq!(resolve_monitor(Some(&m.id.to_uppercase()), 99), Some(m.index));
            assert_eq!(resolve_monitor(None, m.index), Some(m.index));
            assert_eq!(monitors.iter().filter(|o| o.id == m.id || o.name == m.name).count(), 1);
        }
        assert!(monitors.iter().filter(|m| m.primary).count() <= 1);
        let gone = format!("{}x", monitors[0].id);
        assert_eq!(resolve_monitor(Some(&gone), monitors[0].index), None);
        assert_eq!(resolve_monitor(None, 99), None);
    }

    #[test]
    fn the_adapter_is_found_again_after_a_display_change() {
        let Ok((adapter, info)) = find_nvidia_adapter() else {
            return eprintln!("skipping: no NVIDIA card");
        };
        // What refresh_adapter_if_stale does once the factory is stale; a real display change
        // is not for a test to make.
        let again: IDXGIAdapter1 = unsafe {
            let factory: IDXGIFactory4 = all_adapters_factory().unwrap().cast().unwrap();
            factory.EnumAdapterByLuid(adapter.GetDesc1().unwrap().AdapterLuid).unwrap()
        };
        let desc = unsafe { again.GetDesc1() }.unwrap();
        assert_eq!((desc.VendorId, desc.DeviceId), (info.vendor_id, info.device_id));
        assert_eq!(outputs(&again).count(), outputs(&adapter).count());
        for (_, output6, _) in outputs(&again) {
            assert!(is_output_current(&output6));
        }
    }

    #[test]
    fn desc_to_color_epoch_validates_all_primaries_and_g10_scrgb() {
        let mut desc = DXGI_OUTPUT_DESC1 {
            ColorSpace: DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
            RedPrimary: [0.68, 0.32],
            GreenPrimary: [0.265, 0.69],
            BluePrimary: [0.15, 0.06],
            WhitePoint: [0.3127, 0.3290],
            MaxLuminance: 1200.0,
            MinLuminance: 0.01,
            ..Default::default()
        };

        // Valid HDR10 primaries preserved
        let ep = desc_to_color_epoch(&desc, "");
        match ep {
            ColorSpaceEpoch::HdrRec2020Pq { mastering_display, .. } => {
                assert_eq!(mastering_display.max_luminance_nits, 1200.0);
                assert_eq!(mastering_display.red_primary, [0.68, 0.32]);
            }
            _ => panic!("expected HDR epoch"),
        }

        // Invalid blue_primary (<= 0.01) or > 1.0 resets primaries to safe fallback
        desc.BluePrimary = [0.0, 0.06];
        let ep_bad_blue = desc_to_color_epoch(&desc, "");
        match ep_bad_blue {
            ColorSpaceEpoch::HdrRec2020Pq { mastering_display, .. } => {
                assert_eq!(mastering_display.blue_primary, MasteringDisplayMetadata::default().blue_primary);
                assert_eq!(mastering_display.max_luminance_nits, 1200.0);
            }
            _ => panic!("expected HDR epoch"),
        }

        // > 1.0 primary also resets
        desc.BluePrimary = [0.15, 0.06];
        desc.GreenPrimary = [1.2, 0.69];
        let ep_over = desc_to_color_epoch(&desc, "");
        match ep_over {
            ColorSpaceEpoch::HdrRec2020Pq { mastering_display, .. } => {
                assert_eq!(mastering_display.green_primary, MasteringDisplayMetadata::default().green_primary);
            }
            _ => panic!("expected HDR epoch"),
        }

        // G10_NONE_P709 (scRGB Advanced Color) recognized as HDR
        desc.ColorSpace = DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709;
        desc.GreenPrimary = [0.265, 0.69];
        assert!(desc_to_color_epoch(&desc, "").is_hdr());

        // G22_NONE_P709 -> SDR
        desc.ColorSpace = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
        assert!(!desc_to_color_epoch(&desc, "").is_hdr());
    }

    #[test]
    fn desc_to_color_epoch_transitions_sdr_hdr_sdr_cleanly() {
        let mut desc = DXGI_OUTPUT_DESC1 {
            ColorSpace: DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            RedPrimary: [0.68, 0.32],
            GreenPrimary: [0.265, 0.69],
            BluePrimary: [0.15, 0.06],
            WhitePoint: [0.3127, 0.3290],
            MaxLuminance: 1400.0,
            MinLuminance: 0.005,
            ..Default::default()
        };

        // 1. Desktop starts in SDR (G22)
        let ep_sdr_initial = desc_to_color_epoch(&desc, "");
        assert_eq!(ep_sdr_initial, ColorSpaceEpoch::SdrRec709);

        // 2. Game launches with HDR ON / AutoHDR -> G2084 PQ
        desc.ColorSpace = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        let ep_hdr_g2084 = desc_to_color_epoch(&desc, "");
        match ep_hdr_g2084 {
            ColorSpaceEpoch::HdrRec2020Pq {
                mastering_display,
                sdr_white_level_nits,
            } => {
                assert_eq!(mastering_display.max_luminance_nits, 1400.0);
                assert!(sdr_white_level_nits >= 80.0);
            }
            _ => panic!("expected HDR epoch for G2084"),
        }

        // 3. Windowed/scRGB HDR composition -> G10 scRGB
        desc.ColorSpace = DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709;
        desc.MaxLuminance = 1000.0;
        let ep_hdr_g10 = desc_to_color_epoch(&desc, "");
        match ep_hdr_g10 {
            ColorSpaceEpoch::HdrRec2020Pq {
                mastering_display, ..
            } => {
                assert_eq!(mastering_display.max_luminance_nits, 1000.0);
            }
            _ => panic!("expected HDR epoch for G10"),
        }

        // 4. User exits game & toggles HDR OFF -> returns to G22 SDR
        desc.ColorSpace = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
        assert_eq!(desc_to_color_epoch(&desc, ""), ColorSpaceEpoch::SdrRec709);
    }

    #[test]
    fn rtx_4080_capability_detection() {
        let info = NvidiaAdapterInfo {
            name: "NVIDIA GeForce RTX 4080".into(),
            vendor_id: NVIDIA_VENDOR_ID,
            device_id: 0x2704,
            dedicated_vram_mb: 16384,
        };
        let (rtx40, av1, hevc, split) = detect_rtx_capabilities(&info);
        assert!(rtx40);
        assert!(av1);
        assert!(hevc);
        assert!(split);
    }

    #[test]
    fn win11_acm_color_mode_guards_false_hdr_and_preserves_dxgi_fallback() {
        assert_eq!(std::mem::size_of::<DisplayConfigGetAdvancedColorInfo2>(), 36);
        // Win11 24H2 ACM (WCG) / SDR overrides G10_NONE_P709 -> false
        assert!(!resolve_hdr_active(Some(false), true));
        // Explicit HDR mode -> true
        assert!(resolve_hdr_active(Some(true), false));
        // Pre-24H2 (None) falls back to DXGI ColorSpace
        assert!(resolve_hdr_active(None, true));
        assert!(!resolve_hdr_active(None, false));
    }

    #[test]
    fn total_ram_bytes_is_nonzero() {
        assert!(query_total_ram_bytes() > 0);
    }
}
