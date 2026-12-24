use crate::display::{find_nvidia_adapter, NvidiaAdapterInfo};
use anyhow::{anyhow, bail, Context, Result};
use bytemuck::{Pod, Zeroable};
use lumaclip_core::{
    compute_light_stats_from_histogram, ColorSpaceEpoch, HdrLightStats, NIT_HISTOGRAM_BINS,
};
use std::collections::HashMap;
use std::ffi::CString;
use std::sync::OnceLock;
use std::time::Instant;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_1, D3D_SRV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Buffer, ID3D11ComputeShader, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11UnorderedAccessView,
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS,
    D3D11_BUFFER_DESC, D3D11_BUFFER_UAV, D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_MAP_WRITE_DISCARD, D3D11_RESOURCE_MISC_BUFFER_STRUCTURED, D3D11_SDK_VERSION,
    D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_TEX2D_SRV, D3D11_TEX2D_UAV, D3D11_TEXTURE2D_DESC,
    D3D11_UAV_DIMENSION_BUFFER, D3D11_UAV_DIMENSION_TEXTURE2D, D3D11_UNORDERED_ACCESS_VIEW_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010,
    DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16_UNORM,
    DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter1, IDXGIAdapter3, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED,
    DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO,
};

const SHADER_SOURCE: &str = include_str!("shaders/color_convert.hlsl");
const SHADER_ENTRY_POINTS: [&str; 5] = [
    "CS_ScrgbToP010",
    "CS_Rgb10PqToP010",
    "CS_BgraToP010Pq",
    "CS_BgraToP010Sdr",
    "CS_BgraToNv12",
];
/// Converted frames kept for the encoder. A conversion writes the slot that was not
/// written last, and the recorder hands the slot written last to the encoder again while
/// the game shows nothing new. The encoder has taken a frame in by the time
/// `encode_pool_slot` returns, so one slot would do for that; the second is a margin, so
/// that the picture the encoder had last is never the one being overwritten. (There were
/// 3 up to 1.1.0. Each holds a frame of video memory, 11 MB at 1440p.)
pub const OUTPUT_POOL_SIZE: usize = 2;
/// Views of the textures conversion reads from: the two buffers of a game-window capture,
/// or the desktop image and its copy with the mouse pointer, and room for one change-over.
const MAX_SRV_CACHE_ENTRIES: usize = 4;
/// A view not used for this many conversions belongs to a capture that has ended (another
/// game, a resized window, a switch to Full Monitor). It is dropped, because it keeps a
/// whole frame of video memory alive: 29 MB for a 1440p HDR frame.
const SRV_IDLE_CONVERSIONS: u64 = 16;
type SrvCacheKey = (usize, u32, u32, i32);

struct CachedSrv {
    key: SrvCacheKey,
    srv: ID3D11ShaderResourceView,
    /// The conversion (counted in `ColorConvertPipeline::conversions`) that last used it.
    last_used: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ConvertParams {
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
    collect_histogram: u32,
    sdr_white_nits: f32,
    _pad1: u32,
    _pad2: u32,
}

/// Shared D3D11 device bound to the NVIDIA RTX adapter with multithread protection enabled
/// so WGC, DXGI, HLSL shaders, and NVENC all operate zero-copy in the exact same VRAM space.
#[derive(Clone)]
pub struct GpuDeviceContext {
    pub adapter: IDXGIAdapter1,
    pub adapter_info: NvidiaAdapterInfo,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
}

impl GpuDeviceContext {
    pub fn create_nvidia() -> Result<Self> {
        let (adapter, adapter_info) = find_nvidia_adapter()?;
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let feature_levels = [D3D_FEATURE_LEVEL_11_1];

            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("Failed to create D3D11 device on NVIDIA adapter")?;

            let device = device.context("D3D11CreateDevice returned null device")?;
            let context = context.context("D3D11CreateDevice returned null context")?;

            // Mandatory for sharing ID3D11Device across WGC, DXGI, and NVENC DirectX sessions
            let mt: ID3D11Multithread = device
                .cast()
                .context("Failed to query ID3D11Multithread")?;
            let _ = mt.SetMultithreadProtected(true);

            tracing::info!(
                "Initialized D3D11 zero-copy GPU context on {} ({} MB VRAM)",
                adapter_info.name,
                adapter_info.dedicated_vram_mb
            );

            Ok(Self {
                adapter,
                adapter_info,
                device,
                context,
            })
        }
    }

    /// `true` once the D3D11 device has been removed or reset (driver update, GPU crash,
    /// sleep/resume, adapter change). A lost device never recovers: every resource created on it
    /// keeps failing, so the whole context must be recreated with [`Self::create_nvidia`].
    pub fn is_device_lost(&self) -> bool {
        unsafe { self.device.GetDeviceRemovedReason().is_err() }
    }

    /// The question to ask after an error from anything made on this device (capture,
    /// conversion, encoder): is the device itself gone? Then trying again is of no use. Let
    /// go of everything made on it first, the encoder before the pipeline whose textures it
    /// holds and the capturer whose monitor nobody else gets until then, and start again
    /// with [`Self::create_nvidia`], as often as it takes.
    pub fn is_lost_by(&self, error: &anyhow::Error) -> bool {
        let says_so = |e: &windows::core::Error| {
            matches!(
                e.code(),
                DXGI_ERROR_DEVICE_REMOVED
                    | DXGI_ERROR_DEVICE_RESET
                    | DXGI_ERROR_DEVICE_HUNG
                    | DXGI_ERROR_DRIVER_INTERNAL_ERROR
            )
        };
        self.is_device_lost() || error.downcast_ref().is_some_and(says_so)
    }

    /// The video memory this process holds on the graphics card right now, in MiB, as
    /// Windows counts it: every texture made on this device, the encoder's own frames and
    /// whatever the driver adds for them. `None` where Windows cannot tell.
    pub fn process_video_memory_mb(&self) -> Option<f32> {
        let adapter: IDXGIAdapter3 = self.adapter.cast().ok()?;
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        unsafe {
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
                .ok()?;
        }
        Some(info.CurrentUsage as f32 / (1024.0 * 1024.0))
    }
}

struct OutputSlot {
    texture: ID3D11Texture2D,
    uav_y: ID3D11UnorderedAccessView,
    uav_uv: ID3D11UnorderedAccessView,
}

pub struct ConvertedSurface {
    pub slot_index: usize,
    pub texture: ID3D11Texture2D,
    pub format: DXGI_FORMAT,
    pub width: u32,
    pub height: u32,
    pub shader_time_ms: f32,
}

/// Manages the compiled HLSL compute shaders, the P010/NV12 output pool, and 64-bin GPU nit histogram.
pub struct ColorConvertPipeline {
    gpu: GpuDeviceContext,
    cs_scrgb_to_p010: ID3D11ComputeShader,
    cs_rgb10pq_to_p010: ID3D11ComputeShader,
    cs_bgra_to_p010_pq: ID3D11ComputeShader,
    cs_bgra_to_p010_sdr: ID3D11ComputeShader,
    cs_bgra_to_nv12: ID3D11ComputeShader,
    cbuffer: ID3D11Buffer,
    hist_buffer: ID3D11Buffer,
    hist_uav: ID3D11UnorderedAccessView,
    hist_staging: ID3D11Buffer,
    srv_cache: Vec<CachedSrv>,
    /// Counts calls of `convert`; the clock for dropping unused source views.
    conversions: u64,
    pool: Vec<OutputSlot>,
    out_width: u32,
    out_height: u32,
    out_format: DXGI_FORMAT,
    next_slot: usize,
    /// See [`Self::last_converted_slot`].
    last_slot: Option<usize>,
}

impl ColorConvertPipeline {
    pub fn new(
        gpu: GpuDeviceContext,
        out_width: u32,
        out_height: u32,
        use_p010: bool,
    ) -> Result<Self> {
        let cs_scrgb_to_p010 = create_cs(&gpu.device, "CS_ScrgbToP010")?;
        let cs_rgb10pq_to_p010 = create_cs(&gpu.device, "CS_Rgb10PqToP010")?;
        let cs_bgra_to_p010_pq = create_cs(&gpu.device, "CS_BgraToP010Pq")?;
        let cs_bgra_to_p010_sdr = create_cs(&gpu.device, "CS_BgraToP010Sdr")?;
        let cs_bgra_to_nv12 = create_cs(&gpu.device, "CS_BgraToNv12")?;

        let cbuffer = unsafe {
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<ConvertParams>() as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut buf = None;
            gpu.device.CreateBuffer(&desc, None, Some(&mut buf))?;
            buf.context("CreateBuffer cbuffer returned null")?
        };

        let hist_bytes = (NIT_HISTOGRAM_BINS * std::mem::size_of::<u32>()) as u32;
        let (hist_buffer, hist_uav, hist_staging) = unsafe {
            let buf_desc = D3D11_BUFFER_DESC {
                ByteWidth: hist_bytes,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: 4,
                ..Default::default()
            };
            let mut hb = None;
            gpu.device.CreateBuffer(&buf_desc, None, Some(&mut hb))?;
            let hb = hb.context("CreateBuffer hist_buffer returned null")?;

            let mut uav_desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
                ..Default::default()
            };
            uav_desc.Anonymous.Buffer = D3D11_BUFFER_UAV {
                FirstElement: 0,
                NumElements: NIT_HISTOGRAM_BINS as u32,
                Flags: 0,
            };
            let mut huav = None;
            gpu.device
                .CreateUnorderedAccessView(&hb, Some(&uav_desc), Some(&mut huav))?;
            let huav = huav.context("CreateUnorderedAccessView hist returned null")?;

            let stg_desc = D3D11_BUFFER_DESC {
                ByteWidth: hist_bytes,
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                StructureByteStride: 4,
                ..Default::default()
            };
            let mut stg = None;
            gpu.device.CreateBuffer(&stg_desc, None, Some(&mut stg))?;
            let stg = stg.context("CreateBuffer hist_staging returned null")?;
            (hb, huav, stg)
        };

        let out_format = if use_p010 {
            DXGI_FORMAT_P010
        } else {
            DXGI_FORMAT_NV12
        };

        let pool = create_output_pool(&gpu.device, out_width, out_height, out_format)?;

        let mut pipe = Self {
            gpu,
            cs_scrgb_to_p010,
            cs_rgb10pq_to_p010,
            cs_bgra_to_p010_pq,
            cs_bgra_to_p010_sdr,
            cs_bgra_to_nv12,
            cbuffer,
            hist_buffer,
            hist_uav,
            hist_staging,
            srv_cache: Vec::with_capacity(MAX_SRV_CACHE_ENTRIES),
            conversions: 0,
            pool,
            out_width,
            out_height,
            out_format,
            next_slot: 0,
            last_slot: None,
        };
        pipe.clear_histogram();
        Ok(pipe)
    }

    /// Exposes the pre-allocated output textures so `NvencEncoder` can pre-register them once.
    pub fn pool_textures(&self) -> Vec<ID3D11Texture2D> {
        self.pool.iter().map(|s| s.texture.clone()).collect()
    }

    /// The pool slot the last successful [`Self::convert`] wrote, which still holds that
    /// frame: nothing writes to it before the next conversion. `None` before the first
    /// conversion and after the pool was rebuilt for another size or format.
    pub fn last_converted_slot(&self) -> Option<usize> {
        self.last_slot
    }

    pub fn output_dimensions(&self) -> (u32, u32) {
        (self.out_width, self.out_height)
    }

    pub fn output_format(&self) -> DXGI_FORMAT {
        self.out_format
    }

    /// Reallocates output pool if resolution or P010/NV12 format changed.
    pub fn reconfigure(&mut self, out_width: u32, out_height: u32, use_p010: bool) -> Result<()> {
        let fmt = if use_p010 {
            DXGI_FORMAT_P010
        } else {
            DXGI_FORMAT_NV12
        };
        if self.out_width == out_width && self.out_height == out_height && self.out_format == fmt {
            return Ok(());
        }
        // The old frames go with the old pool, also if the new one cannot be made.
        self.last_slot = None;
        self.pool = create_output_pool(&self.gpu.device, out_width, out_height, fmt)?;
        self.srv_cache.clear();
        self.out_width = out_width;
        self.out_height = out_height;
        self.out_format = fmt;
        self.next_slot = 0;
        self.clear_histogram();
        Ok(())
    }

    fn get_or_create_srv(
        &mut self,
        src_tex: &ID3D11Texture2D,
        src_desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<ID3D11ShaderResourceView> {
        let key: SrvCacheKey = (
            src_tex.as_raw() as usize,
            src_desc.Width,
            src_desc.Height,
            src_desc.Format.0,
        );
        self.conversions += 1;
        let now = self.conversions;
        self.srv_cache
            .retain(|cached| now - cached.last_used <= SRV_IDLE_CONVERSIONS);
        if let Some(cached) = self.srv_cache.iter_mut().find(|cached| cached.key == key) {
            cached.last_used = now;
            return Ok(cached.srv.clone());
        }

        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: src_desc.Format,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
            Anonymous: windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        unsafe {
            self.gpu
                .device
                .CreateShaderResourceView(src_tex, Some(&srv_desc), Some(&mut srv))
                .with_context(|| {
                    format!(
                        "Failed to create SRV for captured texture {:?}",
                        src_desc.Format
                    )
                })?;
        }
        let srv = srv.context("CreateShaderResourceView returned null")?;
        if self.srv_cache.len() >= MAX_SRV_CACHE_ENTRIES {
            // Full: the one unused for longest makes room.
            if let Some(oldest) = (0..self.srv_cache.len())
                .min_by_key(|&i| self.srv_cache[i].last_used)
            {
                self.srv_cache.remove(oldest);
            }
        }
        self.srv_cache.push(CachedSrv {
            key,
            srv: srv.clone(),
            last_used: now,
        });
        Ok(srv)
    }

    /// Converts any captured GPU surface (`R16G16B16A16_FLOAT` scRGB, `R10G10B10A2_UNORM` PQ,
    /// or `B8G8R8A8_UNORM` SDR) directly into the next pre-allocated `P010`/`NV12` VRAM slot.
    /// `epoch` is the colour space of the recording, which the encoder labels it with.
    pub fn convert(
        &mut self,
        src_tex: &ID3D11Texture2D,
        epoch: ColorSpaceEpoch,
        collect_histogram: bool,
    ) -> Result<ConvertedSurface> {
        let t0 = Instant::now();
        let is_hdr_mode = epoch.is_hdr();
        unsafe {
            let mut src_desc = D3D11_TEXTURE2D_DESC::default();
            src_tex.GetDesc(&mut src_desc);

            let srv = self.get_or_create_srv(src_tex, &src_desc)?;

            // Dispatch the exact shader matching the input surface format — prevents double-PQ!
            let shader = match src_desc.Format {
                DXGI_FORMAT_R16G16B16A16_FLOAT if !is_hdr_mode => {
                    // The scRGB shader writes PQ / BT.2020 values; the encoder for an SDR
                    // epoch tags the stream BT.709. Skip the frame (a display switching
                    // out of HDR delivers a few of these) instead of recording it wrong.
                    bail!("FP16 capture surface while recording SDR; frame skipped");
                }
                DXGI_FORMAT_R16G16B16A16_FLOAT => &self.cs_scrgb_to_p010,
                DXGI_FORMAT_R10G10B10A2_UNORM if is_hdr_mode => &self.cs_rgb10pq_to_p010,
                _ if is_hdr_mode => &self.cs_bgra_to_p010_pq,
                _ => {
                    if self.out_format == DXGI_FORMAT_P010 {
                        &self.cs_bgra_to_p010_sdr
                    } else {
                        &self.cs_bgra_to_nv12
                    }
                }
            };

            let (src_width, src_height) = converted_part(
                (src_desc.Width, src_desc.Height),
                (self.out_width, self.out_height),
            );
            let params = ConvertParams {
                src_width,
                src_height,
                dst_width: self.out_width,
                dst_height: self.out_height,
                collect_histogram: u32::from(collect_histogram && is_hdr_mode),
                sdr_white_nits: match epoch {
                    ColorSpaceEpoch::HdrRec2020Pq {
                        sdr_white_level_nits,
                        ..
                    } => sdr_white_level_nits,
                    ColorSpaceEpoch::SdrRec709 => 0.0,
                },
                _pad1: 0,
                _pad2: 0,
            };

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.gpu.context.Map(
                &self.cbuffer,
                0,
                D3D11_MAP_WRITE_DISCARD,
                0,
                Some(&mut mapped),
            )?;
            if mapped.pData.is_null() {
                self.gpu.context.Unmap(&self.cbuffer, 0);
                return Err(anyhow!("D3D11 Map(cbuffer) returned null pData"));
            }
            std::ptr::copy_nonoverlapping(
                bytemuck::bytes_of(&params).as_ptr(),
                mapped.pData as *mut u8,
                std::mem::size_of::<ConvertParams>(),
            );
            self.gpu.context.Unmap(&self.cbuffer, 0);

            let slot_idx = self.next_slot;
            self.next_slot = (self.next_slot + 1) % self.pool.len();
            let slot = &self.pool[slot_idx];

            let ctx = &self.gpu.context;
            ctx.CSSetShader(shader, None);
            ctx.CSSetConstantBuffers(0, Some(&[Some(self.cbuffer.clone())]));
            ctx.CSSetShaderResources(0, Some(&[Some(srv)]));
            let uavs = [
                Some(slot.uav_y.clone()),
                Some(slot.uav_uv.clone()),
                Some(self.hist_uav.clone()),
            ];
            ctx.CSSetUnorderedAccessViews(0, 3, Some(uavs.as_ptr()), None);

            // Each thread processes a 2x2 pixel quad -> dispatch over (W/2, H/2)
            let groups_x = (self.out_width / 2).div_ceil(16);
            let groups_y = (self.out_height / 2).div_ceil(16);
            ctx.Dispatch(groups_x, groups_y, 1);

            // Unbind UAVs/SRVs immediately so NVENC can lock the P010/NV12 surface without hazard
            ctx.CSSetShaderResources(0, Some(&[None]));
            let null_uavs = [None, None, None];
            ctx.CSSetUnorderedAccessViews(0, 3, Some(null_uavs.as_ptr()), None);

            self.last_slot = Some(slot_idx);
            Ok(ConvertedSurface {
                slot_index: slot_idx,
                texture: slot.texture.clone(),
                format: self.out_format,
                width: self.out_width,
                height: self.out_height,
                shader_time_ms: t0.elapsed().as_secs_f32() * 1000.0,
            })
        }
    }

    /// Reads back the current GOP's 256-byte GPU nit histogram at GOP boundary, computes
    /// true `p99.9` MaxCLL + MaxFALL, and clears the histogram for the next GOP.
    pub fn drain_hdr_light_stats(&mut self) -> Result<HdrLightStats> {
        unsafe {
            self.gpu
                .context
                .CopyResource(&self.hist_staging, &self.hist_buffer);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.gpu
                .context
                .Map(&self.hist_staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;

            if mapped.pData.is_null() {
                self.gpu.context.Unmap(&self.hist_staging, 0);
                self.clear_histogram();
                return Err(anyhow!("D3D11 Map(hist_staging) returned null pData"));
            }

            let mut bins = [0u32; NIT_HISTOGRAM_BINS];
            std::ptr::copy_nonoverlapping(
                mapped.pData as *const u32,
                bins.as_mut_ptr(),
                NIT_HISTOGRAM_BINS,
            );
            self.gpu.context.Unmap(&self.hist_staging, 0);
            self.clear_histogram();

            Ok(compute_light_stats_from_histogram(&bins))
        }
    }

    pub fn clear_histogram(&mut self) {
        unsafe {
            self.gpu
                .context
                .ClearUnorderedAccessViewUint(&self.hist_uav, &[0u32; 4]);
        }
    }
}

/// The part of a captured picture that is recorded. A window can be an odd number of pixels
/// wide or high and a recording cannot: it goes without the last column or row then. Scaling
/// the whole picture by less than a pixel instead would blur it and take the graphics card 16
/// reads for every pixel.
fn converted_part(captured: (u32, u32), recorded: (u32, u32)) -> (u32, u32) {
    if (captured.0 & !1, captured.1 & !1) == recorded {
        recorded
    } else {
        captured
    }
}

fn create_output_pool(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
) -> Result<Vec<OutputSlot>> {
    let (y_fmt, uv_fmt) = if format == DXGI_FORMAT_P010 {
        (DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R16G16_UNORM)
    } else {
        (DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM)
    };

    let mut pool = Vec::with_capacity(OUTPUT_POOL_SIZE);
    unsafe {
        for _ in 0..OUTPUT_POOL_SIZE {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_UNORDERED_ACCESS | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };

            let mut tex = None;
            device.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let texture = tex.context("CreateTexture2D returned null")?;

            let mut y_uav_desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                Format: y_fmt,
                ViewDimension: D3D11_UAV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            y_uav_desc.Anonymous.Texture2D = D3D11_TEX2D_UAV { MipSlice: 0 };
            let mut uav_y = None;
            device.CreateUnorderedAccessView(&texture, Some(&y_uav_desc), Some(&mut uav_y))?;

            let mut uv_uav_desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                Format: uv_fmt,
                ViewDimension: D3D11_UAV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            uv_uav_desc.Anonymous.Texture2D = D3D11_TEX2D_UAV { MipSlice: 0 };
            let mut uav_uv = None;
            device.CreateUnorderedAccessView(&texture, Some(&uv_uav_desc), Some(&mut uav_uv))?;

            pool.push(OutputSlot {
                texture,
                uav_y: uav_y.context("Y UAV null")?,
                uav_uv: uav_uv.context("UV UAV null")?,
            });
        }
    }
    Ok(pool)
}

/// The compiled entry points of `color_convert.hlsl`. The compiler takes a quarter of a second
/// for each of them, so it runs once per run of the program, and for all of them side by side:
/// no game and no lost graphics device has to wait for that again before it is recorded.
fn shader_bytecode() -> Result<&'static HashMap<&'static str, Vec<u8>>> {
    static CODE: OnceLock<HashMap<&'static str, Vec<u8>>> = OnceLock::new();
    if let Some(code) = CODE.get() {
        return Ok(code);
    }
    let code = std::thread::scope(|scope| {
        SHADER_ENTRY_POINTS
            .map(|entry| (entry, scope.spawn(move || compile_hlsl(SHADER_SOURCE, entry, "cs_5_0"))))
            .into_iter()
            .map(|(entry, compiler)| {
                let code = compiler.join().map_err(|_| anyhow!("the HLSL compiler stopped"))??;
                Ok((entry, code))
            })
            .collect::<Result<_>>()
    })?;
    Ok(CODE.get_or_init(|| code))
}

/// Compiles one entry point of an HLSL source for the given target profile (`cs_5_0`,
/// `vs_5_0`, `ps_5_0`).
pub(crate) fn compile_hlsl(source: &str, entry: &str, target: &str) -> Result<Vec<u8>> {
    let entry_c = CString::new(entry)?;
    let target_c = CString::new(target)?;
    unsafe {
        let mut code: Option<ID3DBlob> = None;
        let mut errs: Option<ID3DBlob> = None;
        let hr = D3DCompile(
            source.as_ptr() as *const _,
            source.len(),
            None,
            None,
            None,
            windows::core::PCSTR(entry_c.as_ptr() as *const u8),
            windows::core::PCSTR(target_c.as_ptr() as *const u8),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errs),
        );
        let bytes = |blob: ID3DBlob| {
            std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
                .to_vec()
        };
        if let Err(e) = hr {
            let err_msg = errs
                .map(|b| String::from_utf8_lossy(&bytes(b)).into_owned())
                .unwrap_or_else(|| e.to_string());
            return Err(anyhow!("HLSL compile failed for {entry}: {err_msg}"));
        }
        code.map(bytes).context("D3DCompile returned null bytecode")
    }
}

fn create_cs(device: &ID3D11Device, entry: &str) -> Result<ID3D11ComputeShader> {
    let code = shader_bytecode()?
        .get(entry)
        .with_context(|| format!("{entry} is not one of the entry points"))?;
    unsafe {
        let mut cs = None;
        device.CreateComputeShader(code, None, Some(&mut cs))?;
        cs.context("CreateComputeShader returned null")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference CPU check matching `color_convert.hlsl` ST.2084 PQ + Limited Range P010 math.
    fn pq_oetf(nits: f64) -> f64 {
        let y = (nits / 10000.0).clamp(0.0, 1.0);
        let m1 = 2610.0 / 16384.0;
        let m2 = 2523.0 / 32.0;
        let c1 = 3424.0 / 4096.0;
        let c2 = 2413.0 / 128.0;
        let c3 = 2392.0 / 128.0;
        let ym1 = y.powf(m1);
        ((c1 + c2 * ym1) / (1.0 + c3 * ym1)).powf(m2)
    }

    #[test]
    fn pq_limited_range_10bit_code_values_are_spec_exact() {
        // 80 nits (scRGB 1.0) -> PQ ~0.4859 -> Limited 10-bit Y = round(64 + 876 * 0.4859) = 490
        let y_80 = (64.0 + 876.0 * pq_oetf(80.0)).round() as u32;
        assert!((489..=491).contains(&y_80), "80 nits Y10={y_80}");

        // 1000 nits (scRGB 12.5) -> PQ ~0.7518 -> Limited 10-bit Y = round(64 + 876 * 0.7518) = 723
        let y_1000 = (64.0 + 876.0 * pq_oetf(1000.0)).round() as u32;
        assert!((722..=724).contains(&y_1000), "1000 nits Y10={y_1000}");

        // 0 nits -> black level = 64 (limited range floor)
        let y_0 = (64.0 + 876.0 * pq_oetf(0.0)).round() as u32;
        assert_eq!(y_0, 64);
    }

    #[test]
    fn p010_quantization_leaves_lower_six_bits_strictly_zero() {
        for code10 in 64..=960u32 {
            let norm = (code10 as f32) * (64.0_f32 / 65535.0_f32);
            let stored_u16 = (norm * 65535.0_f32).round() as u16;
            assert_eq!(stored_u16 & 0x3F, 0, "code10={code10} stored={stored_u16:#06x}");
            assert_eq!((stored_u16 >> 6) as u32, code10);
        }
    }

    #[test]
    fn all_hlsl_compute_shaders_compile_cleanly() {
        let code = shader_bytecode().unwrap_or_else(|e| panic!("{e:#}"));
        for entry in SHADER_ENTRY_POINTS {
            assert!(!code[entry].is_empty(), "{entry}");
        }
    }

    #[test]
    fn a_window_of_an_odd_size_loses_a_line_instead_of_being_scaled() {
        assert_eq!(converted_part((1937, 1119), (1936, 1118)), (1936, 1118));
        assert_eq!(converted_part((1937, 1118), (1936, 1118)), (1936, 1118));
        assert_eq!(converted_part((1936, 1119), (1936, 1118)), (1936, 1118));
        // Nothing to cut.
        assert_eq!(converted_part((1936, 1118), (1936, 1118)), (1936, 1118));
        // A recording that is meant to be smaller shows the whole picture.
        assert_eq!(converted_part((2561, 1441), (1920, 1080)), (2561, 1441));
        assert_eq!(converted_part((3840, 2160), (2560, 1440)), (3840, 2160));
    }

    fn read_p010_staging(
        gpu: &GpuDeviceContext,
        p010_tex: &ID3D11Texture2D,
        width: u32,
        height: u32,
    ) -> (Vec<u16>, Vec<(u16, u16)>) {
        unsafe {
            let stg_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_P010,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut stg: Option<ID3D11Texture2D> = None;
            gpu.device
                .CreateTexture2D(&stg_desc, None, Some(&mut stg))
                .expect("CreateTexture2D P010 staging");
            let stg = stg.expect("P010 staging null");

            gpu.context.CopyResource(&stg, p010_tex);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            gpu.context
                .Map(&stg, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("Map P010 staging");
            assert!(!mapped.pData.is_null());

            let base = mapped.pData as *const u8;
            let row_pitch = mapped.RowPitch as usize;

            let mut y_plane = Vec::with_capacity((width * height) as usize);
            for y in 0..height as usize {
                let row = std::slice::from_raw_parts(
                    base.add(y * row_pitch) as *const u16,
                    width as usize,
                );
                y_plane.extend_from_slice(row);
            }

            let uv_w = (width / 2) as usize;
            let uv_h = (height / 2) as usize;
            let mut uv_plane = Vec::with_capacity(uv_w * uv_h);
            for y in 0..uv_h {
                let row = std::slice::from_raw_parts(
                    base.add((height as usize + y) * row_pitch) as *const u16,
                    uv_w * 2,
                );
                for x in 0..uv_w {
                    uv_plane.push((row[x * 2], row[x * 2 + 1]));
                }
            }

            gpu.context.Unmap(&stg, 0);
            (y_plane, uv_plane)
        }
    }

    fn expected_bt709_p010(r: f64, g: f64, b: f64) -> (u16, u16, u16) {
        let y = 0.212600 * r + 0.715200 * g + 0.072200 * b;
        let cb = -0.114572 * r - 0.385428 * g + 0.500000 * b;
        let cr = 0.500000 * r - 0.454153 * g - 0.045847 * b;
        let y10 = (64.0 + 876.0 * y).clamp(64.0, 940.0).round() as u16;
        let cb10 = (512.0 + 896.0 * cb).clamp(64.0, 960.0).round() as u16;
        let cr10 = (512.0 + 896.0 * cr).clamp(64.0, 960.0).round() as u16;
        (y10, cb10, cr10)
    }

    fn expected_scrgb_bt2020_p010(r: f64, g: f64, b: f64) -> (u16, u16, u16) {
        let r2020 = (0.6274040 * r + 0.3292820 * g + 0.0433136 * b).max(0.0) * 80.0;
        let g2020 = (0.0690970 * r + 0.9195400 * g + 0.0113612 * b).max(0.0) * 80.0;
        let b2020 = (0.0163916 * r + 0.0880132 * g + 0.8955950 * b).max(0.0) * 80.0;

        let pr = pq_oetf(r2020);
        let pg = pq_oetf(g2020);
        let pb = pq_oetf(b2020);

        let y = 0.262700 * pr + 0.678000 * pg + 0.059300 * pb;
        let cb = -0.139630 * pr - 0.360370 * pg + 0.500000 * pb;
        let cr = 0.500000 * pr - 0.459786 * pg - 0.040214 * pb;

        let y10 = (64.0 + 876.0 * y).clamp(64.0, 940.0).round() as u16;
        let cb10 = (512.0 + 896.0 * cb).clamp(64.0, 960.0).round() as u16;
        let cr10 = (512.0 + 896.0 * cr).clamp(64.0, 960.0).round() as u16;
        (y10, cb10, cr10)
    }

    fn solid_bgra_texture(gpu: &GpuDeviceContext, width: u32, height: u32) -> ID3D11Texture2D {
        bgra_texture(gpu, width, height, |_, _| 0x80)
    }

    /// A picture in shades of grey: `level` gives the sRGB value of a pixel.
    fn bgra_texture(
        gpu: &GpuDeviceContext,
        width: u32,
        height: u32,
        level: impl Fn(u32, u32) -> u8,
    ) -> ID3D11Texture2D {
        use windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

        let pixels: Vec<u8> =
            (0..width * height).flat_map(|i| [level(i % width, i / width); 4]).collect();
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr() as *const _,
                SysMemPitch: width * 4,
                SysMemSlicePitch: 0,
            };
            let mut tex = None;
            gpu.device
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
                .expect("CreateTexture2D");
            tex.expect("texture null")
        }
    }

    /// Runs where the recorder itself can run (an NVIDIA adapter).
    #[test]
    fn the_frame_before_stays_in_its_slot_until_the_next_conversion() {
        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipped: no NVIDIA adapter");
            return;
        };
        let mut pipe = ColorConvertPipeline::new(gpu.clone(), 64, 64, true).expect("pipeline");
        assert_eq!(pipe.pool_textures().len(), OUTPUT_POOL_SIZE);
        assert_eq!(OUTPUT_POOL_SIZE, 2);
        assert_eq!(pipe.last_converted_slot(), None, "nothing converted yet");

        let src = solid_bgra_texture(&gpu, 64, 64);
        let first = pipe.convert(&src, ColorSpaceEpoch::SdrRec709, false).expect("convert");
        assert_eq!(pipe.last_converted_slot(), Some(first.slot_index));
        let second = pipe.convert(&src, ColorSpaceEpoch::SdrRec709, false).expect("convert");
        assert_ne!(second.slot_index, first.slot_index, "the frame before must not be overwritten");
        assert_eq!(pipe.last_converted_slot(), Some(second.slot_index));

        // Same size and format: the pool and its frames are kept.
        pipe.reconfigure(64, 64, true).expect("reconfigure to the same");
        assert_eq!(pipe.last_converted_slot(), Some(second.slot_index));
        // Another size: a new pool, nothing in it yet.
        pipe.reconfigure(128, 64, true).expect("reconfigure");
        assert_eq!(pipe.last_converted_slot(), None);
        assert_eq!(pipe.pool_textures().len(), OUTPUT_POOL_SIZE);
    }

    /// A recording of an HDR display on which SDR white has this brightness.
    fn hdr_epoch(sdr_white_level_nits: f32) -> ColorSpaceEpoch {
        ColorSpaceEpoch::HdrRec2020Pq { mastering_display: Default::default(), sdr_white_level_nits }
    }

    /// What Windows hands over when an SDR game has an HDR display to itself. Runs where the
    /// recorder itself can run (an NVIDIA adapter).
    #[test]
    fn an_sdr_picture_in_an_hdr_recording_is_as_bright_as_windows_shows_it() {
        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipped: no NVIDIA adapter");
            return;
        };
        let mut pipe = ColorConvertPipeline::new(gpu.clone(), 64, 64, true).expect("pipeline");
        // Left half white, right half a middle grey.
        let picture = bgra_texture(&gpu, 64, 64, |x, _| if x < 32 { 255 } else { 128 });
        for white_nits in [80.0, 200.0, 480.0] {
            let out = pipe.convert(&picture, hdr_epoch(white_nits), true).expect("convert");
            let (y, uv) = read_p010_staging(&gpu, &out.texture, 64, 64);
            let grey = ((128.0_f64 / 255.0 + 0.055) / 1.055).powf(2.4);
            for (x, linear) in [(8usize, 1.0), (56, grey)] {
                // scRGB counts in units of 80 nits.
                let scrgb = linear * f64::from(white_nits) / 80.0;
                let expected = expected_scrgb_bt2020_p010(scrgb, scrgb, scrgb);
                let at = 32 * 64 + x;
                let (cb, cr) = uv[16 * 32 + x / 2];
                let got = (y[at] >> 6, cb >> 6, cr >> 6);
                assert!(
                    got.0.abs_diff(expected.0) <= 1
                        && got.1.abs_diff(expected.1) <= 1
                        && got.2.abs_diff(expected.2) <= 1,
                    "SDR white at {white_nits} nits, level {linear:.3}: {got:?}, expected {expected:?}"
                );
            }
            // The clip's brightness figures know this picture too.
            let stats = pipe.drain_hdr_light_stats().expect("light stats");
            let peak = f32::from(stats.max_cll) / white_nits;
            assert!((0.85..=1.15).contains(&peak), "{white_nits} nits measured as {stats:?}");
        }
    }

    /// Runs where the recorder itself can run (an NVIDIA adapter).
    #[test]
    fn a_picture_of_an_odd_size_is_recorded_pixel_for_pixel() {
        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipped: no NVIDIA adapter");
            return;
        };
        let mut pipe = ColorConvertPipeline::new(gpu.clone(), 64, 48, true).expect("pipeline");
        // A chessboard: the slightest resampling turns it grey.
        let board = bgra_texture(&gpu, 65, 49, |x, y| if (x + y) % 2 == 0 { 255 } else { 0 });
        let out = pipe.convert(&board, ColorSpaceEpoch::SdrRec709, false).expect("convert");
        let (luma, _) = read_p010_staging(&gpu, &out.texture, 64, 48);
        for (i, code) in luma.iter().enumerate() {
            let white = (i % 64 + i / 64) % 2 == 0;
            assert_eq!(code >> 6, if white { 940 } else { 64 }, "pixel {}, {}", i % 64, i / 64);
        }
    }

    /// Runs where the recorder itself can run (an NVIDIA adapter).
    #[test]
    fn views_of_textures_no_longer_captured_are_let_go() {
        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipped: no NVIDIA adapter");
            return;
        };
        let mut pipe = ColorConvertPipeline::new(gpu.clone(), 64, 64, true).expect("pipeline");

        // A capture that alternates between two buffers keeps exactly their two views.
        let a = solid_bgra_texture(&gpu, 64, 64);
        let b = solid_bgra_texture(&gpu, 64, 64);
        for _ in 0..40 {
            pipe.convert(&a, ColorSpaceEpoch::SdrRec709, false).expect("convert a");
            pipe.convert(&b, ColorSpaceEpoch::SdrRec709, false).expect("convert b");
        }
        assert_eq!(pipe.srv_cache.len(), 2);

        // The capture changes to other textures: the old views go once they have been
        // idle long enough, and with them the last references to the old textures.
        let c = solid_bgra_texture(&gpu, 64, 64);
        pipe.convert(&c, ColorSpaceEpoch::SdrRec709, false).expect("convert c");
        assert_eq!(pipe.srv_cache.len(), 3, "the old views are still inside their grace period");
        for _ in 0..SRV_IDLE_CONVERSIONS {
            pipe.convert(&c, ColorSpaceEpoch::SdrRec709, false).expect("convert c");
        }
        assert_eq!(pipe.srv_cache.len(), 1);
        let a_raw = a.as_raw() as usize;
        assert!(pipe.srv_cache.iter().all(|cached| cached.key.0 != a_raw));

        // Never more than the cap, however many textures pass through in a row.
        let many: Vec<_> = (0..MAX_SRV_CACHE_ENTRIES + 3)
            .map(|_| solid_bgra_texture(&gpu, 64, 64))
            .collect();
        for tex in &many {
            pipe.convert(tex, ColorSpaceEpoch::SdrRec709, false).expect("convert");
            assert!(pipe.srv_cache.len() <= MAX_SRV_CACHE_ENTRIES);
        }
        let newest = many.last().expect("made above").as_raw() as usize;
        assert!(pipe.srv_cache.iter().any(|cached| cached.key.0 == newest));
    }

    /// Runs where the recorder itself can run (an NVIDIA adapter).
    #[test]
    fn windows_reports_this_process_video_memory() {
        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipped: no NVIDIA adapter");
            return;
        };
        let Some(before) = gpu.process_video_memory_mb() else {
            eprintln!("skipped: Windows does not report video memory for this adapter");
            return;
        };
        assert!(before.is_finite() && before >= 0.0);
        // 64 MiB of textures made here have to be in the figure while they are alive.
        // (Not "64 more than before": the figure is the whole process's, and other tests
        // make and free textures at the same time.)
        let textures: Vec<_> = (0..4).map(|_| solid_bgra_texture(&gpu, 2048, 2048)).collect();
        unsafe { gpu.context.Flush() };
        let with_textures = gpu.process_video_memory_mb().expect("reported a moment ago");
        assert!(
            with_textures >= 48.0,
            "the process holds four 16 MiB textures and Windows reports {with_textures:.1} MiB"
        );
        drop(textures);
    }

    #[test]
    fn gpu_color_bars_conversion_matches_bt709_and_bt2020_specs() {
        use windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

        let gpu = GpuDeviceContext::create_nvidia()
            .expect("NVIDIA D3D11 device required for live HLSL color-bar test");

        // 5 vertical bars (Red, Green, Blue, White, Black), 4x4 pixels each -> 20x4 (even aligned)
        let bar_w = 4u32;
        let width = bar_w * 5;
        let height = 4u32;
        let mut pipe = ColorConvertPipeline::new(gpu.clone(), width, height, true)
            .expect("ColorConvertPipeline::new");

        // 1. BGRA8 SDR color bars: [B, G, R, A] byte order
        let bgra_bars: [[u8; 4]; 5] = [
            [0, 0, 255, 255],     // Pure Red
            [0, 255, 0, 255],     // Pure Green
            [255, 0, 0, 255],     // Pure Blue
            [255, 255, 255, 255], // Pure White
            [0, 0, 0, 255],       // Pure Black
        ];
        let mut bgra_pixels = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let bar = (x / bar_w) as usize;
                let idx = ((y * width + x) * 4) as usize;
                bgra_pixels[idx..idx + 4].copy_from_slice(&bgra_bars[bar]);
            }
        }

        let bgra_tex = unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: bgra_pixels.as_ptr() as *const _,
                SysMemPitch: width * 4,
                SysMemSlicePitch: 0,
            };
            let mut tex = None;
            gpu.device
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
                .expect("CreateTexture2D BGRA");
            tex.expect("BGRA texture null")
        };

        let sdr_out = pipe.convert(&bgra_tex, ColorSpaceEpoch::SdrRec709, false).expect("CS_BgraToP010Sdr");
        assert_eq!(sdr_out.format, DXGI_FORMAT_P010);
        let (sdr_y, sdr_uv) = read_p010_staging(&gpu, &sdr_out.texture, width, height);

        for &raw in &sdr_y {
            assert_eq!(raw & 0x3F, 0, "SDR P010 Y lower 6 bits must be 0, got {raw:#06x}");
        }
        for &(cb, cr) in &sdr_uv {
            assert_eq!(cb & 0x3F, 0, "SDR P010 Cb lower 6 bits must be 0, got {cb:#06x}");
            assert_eq!(cr & 0x3F, 0, "SDR P010 Cr lower 6 bits must be 0, got {cr:#06x}");
        }

        let rgb_bars = [
            (1.0, 0.0, 0.0), // Red
            (0.0, 1.0, 0.0), // Green
            (0.0, 0.0, 1.0), // Blue
            (1.0, 1.0, 1.0), // White
            (0.0, 0.0, 0.0), // Black
        ];
        for (bar_idx, &(r, g, b)) in rgb_bars.iter().enumerate() {
            let (ey, ecb, ecr) = expected_bt709_p010(r, g, b);
            let px = bar_idx * (bar_w as usize) + 1;
            let got_y = sdr_y[px] >> 6;
            let uv_idx = bar_idx * ((bar_w / 2) as usize);
            let got_cb = sdr_uv[uv_idx].0 >> 6;
            let got_cr = sdr_uv[uv_idx].1 >> 6;
            assert!(
                got_y.abs_diff(ey) <= 1 && got_cb.abs_diff(ecb) <= 1 && got_cr.abs_diff(ecr) <= 1,
                "BT.709 bar {bar_idx} mismatch: got Y={got_y},Cb={got_cb},Cr={got_cr} vs expected Y={ey},Cb={ecb},Cr={ecr}"
            );
        }

        // 2. scRGB FP16 HDR color bars (12.5 = 1000 nits, exact IEEE 754 fp16 0x4A40; 1.0 = 0x3C00; 0.0 = 0x0000)
        const F16_ZERO: u16 = 0x0000;
        const F16_ONE: u16 = 0x3C00;
        const F16_12_5: u16 = 0x4A40;
        let scrgb_bars: [[u16; 4]; 5] = [
            [F16_12_5, F16_ZERO, F16_ZERO, F16_ONE], // Pure Red 1000 nits
            [F16_ZERO, F16_12_5, F16_ZERO, F16_ONE], // Pure Green 1000 nits
            [F16_ZERO, F16_ZERO, F16_12_5, F16_ONE], // Pure Blue 1000 nits
            [F16_12_5, F16_12_5, F16_12_5, F16_ONE], // Pure White 1000 nits
            [F16_ZERO, F16_ZERO, F16_ZERO, F16_ONE], // Pure Black 0 nits
        ];
        let mut scrgb_pixels = vec![0u16; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let bar = (x / bar_w) as usize;
                let idx = ((y * width + x) * 4) as usize;
                scrgb_pixels[idx..idx + 4].copy_from_slice(&scrgb_bars[bar]);
            }
        }

        let scrgb_tex = unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: scrgb_pixels.as_ptr() as *const _,
                SysMemPitch: width * 8,
                SysMemSlicePitch: 0,
            };
            let mut tex = None;
            gpu.device
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
                .expect("CreateTexture2D scRGB");
            tex.expect("scRGB texture null")
        };

        let hdr_out = pipe.convert(&scrgb_tex, hdr_epoch(240.0), true).expect("CS_ScrgbToP010");
        assert_eq!(hdr_out.format, DXGI_FORMAT_P010);
        let (hdr_y, hdr_uv) = read_p010_staging(&gpu, &hdr_out.texture, width, height);

        for &raw in &hdr_y {
            assert_eq!(raw & 0x3F, 0, "HDR P010 Y lower 6 bits must be 0, got {raw:#06x}");
        }
        for &(cb, cr) in &hdr_uv {
            assert_eq!(cb & 0x3F, 0, "HDR P010 Cb lower 6 bits must be 0, got {cb:#06x}");
            assert_eq!(cr & 0x3F, 0, "HDR P010 Cr lower 6 bits must be 0, got {cr:#06x}");
        }

        let scrgb_vals = [
            (12.5, 0.0, 0.0),
            (0.0, 12.5, 0.0),
            (0.0, 0.0, 12.5),
            (12.5, 12.5, 12.5),
            (0.0, 0.0, 0.0),
        ];
        for (bar_idx, &(r, g, b)) in scrgb_vals.iter().enumerate() {
            let (ey, ecb, ecr) = expected_scrgb_bt2020_p010(r, g, b);
            let px = bar_idx * (bar_w as usize) + 1;
            let got_y = hdr_y[px] >> 6;
            let uv_idx = bar_idx * ((bar_w / 2) as usize);
            let got_cb = hdr_uv[uv_idx].0 >> 6;
            let got_cr = hdr_uv[uv_idx].1 >> 6;
            assert!(
                got_y.abs_diff(ey) <= 1 && got_cb.abs_diff(ecb) <= 1 && got_cr.abs_diff(ecr) <= 1,
                "BT.2020 PQ bar {bar_idx} mismatch: got Y={got_y},Cb={got_cb},Cr={got_cr} vs expected Y={ey},Cb={ecb},Cr={ecr}"
            );
        }

        let stats = pipe.drain_hdr_light_stats().expect("drain_hdr_light_stats");
        assert!(stats.max_cll >= 800, "Expected ~1000-nit histogram peak, got {}", stats.max_cll);
    }
}
