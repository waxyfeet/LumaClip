use crate::sys::*;
use anyhow::{anyhow, Context, Result};
use lumaclip_core::{ColorSpaceEpoch, EncoderMode, ResolvedEncodeParams, VideoCodec};
use std::ffi::c_void;
use std::time::Instant;
use windows::core::{Interface, Owned};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext3, ID3D11Texture2D, D3D11_CONTEXT_TYPE_ALL,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_P010};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

pub const DEFAULT_GOP_SECS: u32 = 3;

/// The error when the driver allows no further session: other programs have them all.
pub const EVERY_ENCODER_IS_TAKEN: &str =
    "too many programs are using the graphics card's video encoder at the same time";

/// Computes the NVENC IDR/GOP interval in frames for the configured FPS (3-second GOPs).
pub fn gop_length_frames(fps: u32) -> u32 {
    fps.max(1).saturating_mul(DEFAULT_GOP_SECS)
}

#[derive(Debug, Clone)]
pub struct NvencCapabilities {
    pub driver_nvenc_version: (u32, u32),
    pub supports_av1_10bit: bool,
    pub supports_hevc_10bit: bool,
    pub supports_split_frame: bool,
}

#[derive(Debug, Clone)]
pub struct NvencSessionConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: VideoCodec,
    pub input_format: DXGI_FORMAT,
    pub color_epoch: ColorSpaceEpoch,
    pub rate_control: ResolvedEncodeParams,
}

impl NvencSessionConfig {
    /// Validates geometry, alignment, and rate-control bounds before opening an NVENC session.
    pub fn validate(&self) -> Result<()> {
        if self.width < 64 || self.height < 64 {
            return Err(anyhow!(
                "Invalid NVENC dimensions {}x{} (minimum 64x64)",
                self.width,
                self.height
            ));
        }
        if self.width % 2 != 0 || self.height % 2 != 0 {
            return Err(anyhow!(
                "NVENC requires even-aligned dimensions, got {}x{}",
                self.width,
                self.height
            ));
        }
        if !(1..=240).contains(&self.fps) {
            return Err(anyhow!("Invalid NVENC fps {} (expected 1..=240)", self.fps));
        }
        if self.rate_control.max_bitrate_kbps == 0 {
            return Err(anyhow!("NVENC max_bitrate_kbps must be > 0"));
        }
        Ok(())
    }
}

/// What an [`EncoderMode`] asks of NVENC. NVIDIA's guide (section "Encoder Features
/// using CUDA") lists two-pass rate control and every adaptive quantization mode as work
/// done on the CUDA cores, which a game renders on too; the encoder hardware itself is
/// separate from them. `Performance` therefore uses neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ModeSettings {
    preset: (GUID, &'static str),
    /// Tried when the driver does not have the first preset.
    fallback: (GUID, &'static str),
    /// A first pass at quarter size before the real one; it also takes video memory.
    two_pass: bool,
    /// Spatial adaptive quantization.
    spatial_aq: bool,
}

fn mode_settings(mode: EncoderMode) -> ModeSettings {
    match mode {
        EncoderMode::Performance => ModeSettings {
            preset: (NV_ENC_PRESET_P4_GUID, "P4"),
            fallback: (NV_ENC_PRESET_P3_GUID, "P3"),
            two_pass: false,
            spatial_aq: false,
        },
        EncoderMode::Quality => ModeSettings {
            preset: (NV_ENC_PRESET_P6_GUID, "P6"),
            fallback: (NV_ENC_PRESET_P5_GUID, "P5"),
            two_pass: true,
            spatial_aq: true,
        },
    }
}

#[derive(Debug, Clone)]
pub struct EncodedVideoPacket {
    pub data: Vec<u8>,
    pub pts_us: i64,
    pub duration_us: i64,
    pub is_keyframe: bool,
    /// How long the encoder takes for a picture that is ready, measured once a second. The
    /// packets in between carry the last figure on; 0 until there is one.
    pub encode_time_ms: f32,
}

struct RegisteredSurface {
    _texture: ID3D11Texture2D,
    registered_ptr: NV_ENC_REGISTERED_PTR,
}

/// Tells when the graphics card has done what was queued for it, above all the conversion of
/// the picture that is to be encoded.
struct PictureReady {
    context: ID3D11DeviceContext3,
    event: Owned<HANDLE>,
}

impl PictureReady {
    fn new(device: &ID3D11Device) -> windows::core::Result<Self> {
        unsafe {
            Ok(Self {
                context: device.GetImmediateContext()?.cast()?,
                event: Owned::new(CreateEventW(None, false, false, None)?),
            })
        }
    }

    /// `false` when it took so long that there is something wrong.
    fn wait(&self) -> bool {
        unsafe {
            // An answer that came too late the last time is none for this time.
            let _ = ResetEvent(*self.event);
            self.context.Flush1(D3D11_CONTEXT_TYPE_ALL, *self.event);
            WaitForSingleObject(*self.event, 100) == WAIT_OBJECT_0
        }
    }
}

struct BitstreamLockGuard<'a> {
    api: &'a NvencApi,
    encoder: *mut c_void,
    bitstream_buf: NV_ENC_OUTPUT_PTR,
}

impl Drop for BitstreamLockGuard<'_> {
    fn drop(&mut self) {
        if let Some(unlock_fn) = self.api.fns.nvEncUnlockBitstream {
            unsafe {
                let _ = unlock_fn(self.encoder, self.bitstream_buf);
            }
        }
    }
}

/// Zero-copy NVIDIA DirectX NVENC encoder targeting RTX 40-series and newer GPUs.
///
/// Binds directly to the D3D11 device shared with capture & HLSL shaders, pre-registering
/// the reusable `P010` / `NV12` textures so encoding performs zero CPU readbacks and
/// zero per-frame allocations.
pub struct NvencEncoder {
    api: &'static NvencApi,
    encoder: *mut c_void,
    bitstream_buf: NV_ENC_OUTPUT_PTR,
    registered_pool: Vec<RegisteredSurface>,
    config: NvencSessionConfig,
    frame_index: u32,
    /// `None`: the time the encoder takes cannot be measured, which is no reason not to record.
    picture_ready: Option<PictureReady>,
    /// See [`EncodedVideoPacket::encode_time_ms`].
    encode_time_ms: f32,
}

unsafe impl Send for NvencEncoder {}

impl NvencEncoder {
    /// Probes RTX 40-series+ NVENC capabilities on the given D3D11 device.
    pub fn probe_capabilities(device: &ID3D11Device) -> Result<NvencCapabilities> {
        let api = load_nvenc_api()?;
        let session = open_dx11_session(api, device)?;

        // A closure, so that the session is closed after an error too.
        let result = (|| unsafe {
            let mut guid_count = 0u32;
            let get_count = api.fns.nvEncGetEncodeGUIDCount.context("missing nvEncGetEncodeGUIDCount")?;
            let get_guids = api.fns.nvEncGetEncodeGUIDs.context("missing nvEncGetEncodeGUIDs")?;
            check_nv(get_count(session, &mut guid_count), "nvEncGetEncodeGUIDCount")?;

            let mut guids = vec![GUID::default(); guid_count as usize];
            let mut returned = 0u32;
            check_nv(
                get_guids(session, guids.as_mut_ptr(), guid_count, &mut returned),
                "nvEncGetEncodeGUIDs",
            )?;

            let has_av1 = guids[..returned as usize].contains(&NV_ENC_CODEC_AV1_GUID);
            let has_hevc = guids[..returned as usize].contains(&NV_ENC_CODEC_HEVC_GUID);

            let supports_av1_10bit = has_av1
                && query_cap(api, session, NV_ENC_CODEC_AV1_GUID, _NV_ENC_CAPS::NV_ENC_CAPS_SUPPORT_10BIT_ENCODE) > 0;
            let supports_hevc_10bit = has_hevc
                && query_cap(api, session, NV_ENC_CODEC_HEVC_GUID, _NV_ENC_CAPS::NV_ENC_CAPS_SUPPORT_10BIT_ENCODE) > 0;
            let num_engines = if has_av1 {
                query_cap(api, session, NV_ENC_CODEC_AV1_GUID, _NV_ENC_CAPS::NV_ENC_CAPS_NUM_ENCODER_ENGINES)
            } else {
                1
            };
            let supports_split_frame = num_engines >= 2;

            Ok(NvencCapabilities {
                driver_nvenc_version: (api.driver_major, api.driver_minor),
                supports_av1_10bit,
                supports_hevc_10bit,
                supports_split_frame,
            })
        })();

        close_session(api, session);
        result
    }

    /// Initializes a zero-copy NVENC session bound to `device` and pre-registers `pool_textures`.
    pub fn new(
        device: &ID3D11Device,
        pool_textures: &[ID3D11Texture2D],
        config: NvencSessionConfig,
    ) -> Result<Self> {
        config.validate()?;
        if pool_textures.is_empty() {
            return Err(anyhow!("NVENC requires at least one pre-allocated pool texture"));
        }

        let api = load_nvenc_api()?;
        let encoder = open_dx11_session(api, device)?;

        // Construct `Self` immediately so `Drop` cleans up `bitstream_buf`, any partially
        // registered `registered_pool` entries, and `encoder` if any init step fails.
        let mut this = Self {
            api,
            encoder,
            bitstream_buf: std::ptr::null_mut(),
            registered_pool: Vec::with_capacity(pool_textures.len()),
            config,
            frame_index: 0,
            picture_ready: PictureReady::new(device).ok(),
            encode_time_ms: 0.0,
        };

        unsafe {
            let codec_guid = match this.config.codec {
                VideoCodec::Av110Bit => NV_ENC_CODEC_AV1_GUID,
                VideoCodec::Hevc10Bit => NV_ENC_CODEC_HEVC_GUID,
            };
            let tuning_info = NV_ENC_TUNING_INFO::NV_ENC_TUNING_INFO_HIGH_QUALITY;

            // Fetch driver-recommended preset base config via MaybeUninit (safe for non-zero Rust enums).
            // The preset comes from the encoder mode; its neighbour is tried if the driver
            // does not have it.
            let get_preset = this
                .api
                .fns
                .nvEncGetEncodePresetConfigEx
                .context("missing nvEncGetEncodePresetConfigEx")?;

            let mode = mode_settings(this.config.rate_control.encoder_mode);
            let (mut preset_guid, mut preset_name) = mode.preset;
            let mut preset_uninit = std::mem::MaybeUninit::<NV_ENC_PRESET_CONFIG>::zeroed();
            let mut preset_ptr = preset_uninit.as_mut_ptr();
            (*preset_ptr).version = NV_ENC_PRESET_CONFIG_VER;
            (*preset_ptr).presetCfg.version = NV_ENC_CONFIG_VER;

            if let Err(first_err) = check_nv(
                get_preset(
                    this.encoder,
                    codec_guid,
                    preset_guid,
                    tuning_info,
                    preset_ptr,
                ),
                "nvEncGetEncodePresetConfigEx",
            ) {
                tracing::warn!(
                    "NVENC preset {preset_name} unavailable ({first_err}); falling back to {}",
                    mode.fallback.1
                );
                (preset_guid, preset_name) = mode.fallback;
                preset_uninit = std::mem::MaybeUninit::<NV_ENC_PRESET_CONFIG>::zeroed();
                preset_ptr = preset_uninit.as_mut_ptr();
                (*preset_ptr).version = NV_ENC_PRESET_CONFIG_VER;
                (*preset_ptr).presetCfg.version = NV_ENC_CONFIG_VER;
                check_nv(
                    get_preset(
                        this.encoder,
                        codec_guid,
                        preset_guid,
                        tuning_info,
                        preset_ptr,
                    ),
                    "nvEncGetEncodePresetConfigEx (fallback preset)",
                )?;
            }

            let mut enc_cfg_uninit = std::mem::MaybeUninit::<NV_ENC_CONFIG>::zeroed();
            std::ptr::copy_nonoverlapping(
                std::ptr::addr_of!((*preset_ptr).presetCfg),
                enc_cfg_uninit.as_mut_ptr(),
                1,
            );
            let enc_cfg = &mut *enc_cfg_uninit.as_mut_ptr();
            let gop_frames = gop_length_frames(this.config.fps);
            enc_cfg.version = NV_ENC_CONFIG_VER;
            enc_cfg.gopLength = gop_frames; // 3-second IDR GOP balances compact size & fast ring slicing
            enc_cfg.frameIntervalP = 1;     // IPPP (zero B-frames = zero reorder latency, instant seek)

            apply_rate_control_params(&mut enc_cfg.rcParams, &this.config.rate_control);

            let is_10bit = this.config.input_format == DXGI_FORMAT_P010;
            let is_hdr = this.config.color_epoch.is_hdr();

            match this.config.codec {
                VideoCodec::Av110Bit => {
                    enc_cfg.profileGUID = NV_ENC_AV1_PROFILE_MAIN_GUID;
                    let av1 = &mut enc_cfg.encodeCodecConfig.av1Config;
                    av1.idrPeriod = gop_frames;
                    av1.set_repeatSeqHdr(1);
                    av1.set_pixelBitDepthMinus8(if is_10bit { 2 } else { 0 });
                    av1.set_inputPixelBitDepthMinus8(if is_10bit { 2 } else { 0 });
                    av1.colorRange = 0; // TV / Limited Range [64..940]

                    if is_hdr {
                        av1.colorPrimaries = _NV_ENC_VUI_COLOR_PRIMARIES::NV_ENC_VUI_COLOR_PRIMARIES_BT2020;
                        av1.transferCharacteristics = _NV_ENC_VUI_TRANSFER_CHARACTERISTIC::NV_ENC_VUI_TRANSFER_CHARACTERISTIC_SMPTE2084;
                        av1.matrixCoefficients = _NV_ENC_VUI_MATRIX_COEFFS::NV_ENC_VUI_MATRIX_COEFFS_BT2020_NCL;
                        av1.chromaSamplePosition = 2; // Colocated (Top-Left for BT.2020)
                    } else {
                        av1.colorPrimaries = _NV_ENC_VUI_COLOR_PRIMARIES::NV_ENC_VUI_COLOR_PRIMARIES_BT709;
                        av1.transferCharacteristics = _NV_ENC_VUI_TRANSFER_CHARACTERISTIC::NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
                        av1.matrixCoefficients = _NV_ENC_VUI_MATRIX_COEFFS::NV_ENC_VUI_MATRIX_COEFFS_BT709;
                        av1.chromaSamplePosition = 1; // Vertical (Left for BT.709)
                    }
                }
                VideoCodec::Hevc10Bit => {
                    enc_cfg.profileGUID = if is_10bit {
                        NV_ENC_HEVC_PROFILE_MAIN10_GUID
                    } else {
                        NV_ENC_HEVC_PROFILE_MAIN_GUID
                    };
                    let hevc = &mut enc_cfg.encodeCodecConfig.hevcConfig;
                    hevc.idrPeriod = gop_frames;
                    hevc.set_repeatSPSPPS(1);
                    hevc.set_pixelBitDepthMinus8(if is_10bit { 2 } else { 0 });

                    let vui = &mut hevc.hevcVUIParameters;
                    vui.videoSignalTypePresentFlag = 1;
                    vui.videoFormat = _NV_ENC_VUI_VIDEO_FORMAT::NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
                    vui.videoFullRangeFlag = 0; // TV / Limited Range
                    vui.colourDescriptionPresentFlag = 1;
                    if is_hdr {
                        vui.colourPrimaries = _NV_ENC_VUI_COLOR_PRIMARIES::NV_ENC_VUI_COLOR_PRIMARIES_BT2020;
                        vui.transferCharacteristics = _NV_ENC_VUI_TRANSFER_CHARACTERISTIC::NV_ENC_VUI_TRANSFER_CHARACTERISTIC_SMPTE2084;
                        vui.colourMatrix = _NV_ENC_VUI_MATRIX_COEFFS::NV_ENC_VUI_MATRIX_COEFFS_BT2020_NCL;
                        vui.chromaSampleLocationFlag = 1;
                        vui.chromaSampleLocationTop = 2;
                        vui.chromaSampleLocationBot = 2;
                    } else {
                        vui.colourPrimaries = _NV_ENC_VUI_COLOR_PRIMARIES::NV_ENC_VUI_COLOR_PRIMARIES_BT709;
                        vui.transferCharacteristics = _NV_ENC_VUI_TRANSFER_CHARACTERISTIC::NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
                        vui.colourMatrix = _NV_ENC_VUI_MATRIX_COEFFS::NV_ENC_VUI_MATRIX_COEFFS_BT709;
                        vui.chromaSampleLocationFlag = 1;
                        vui.chromaSampleLocationTop = 0;
                        vui.chromaSampleLocationBot = 0;
                    }
                }
            }

            let nv_buf_fmt = if is_10bit {
                _NV_ENC_BUFFER_FORMAT::NV_ENC_BUFFER_FORMAT_YUV420_10BIT
            } else {
                _NV_ENC_BUFFER_FORMAT::NV_ENC_BUFFER_FORMAT_NV12
            };

            let mut init_uninit = std::mem::MaybeUninit::<NV_ENC_INITIALIZE_PARAMS>::zeroed();
            let init_params = &mut *init_uninit.as_mut_ptr();
            init_params.version = NV_ENC_INITIALIZE_PARAMS_VER;
            init_params.encodeGUID = codec_guid;
            init_params.presetGUID = preset_guid;
            init_params.encodeWidth = this.config.width;
            init_params.encodeHeight = this.config.height;
            init_params.darWidth = this.config.width;
            init_params.darHeight = this.config.height;
            init_params.frameRateNum = this.config.fps;
            init_params.frameRateDen = 1;
            init_params.enablePTD = 1;
            init_params.enableEncodeAsync = 0;
            init_params.encodeConfig = enc_cfg_uninit.as_mut_ptr();
            init_params.maxEncodeWidth = this.config.width;
            init_params.maxEncodeHeight = this.config.height;
            init_params.tuningInfo = tuning_info;
            init_params.bufferFormat = nv_buf_fmt;

            // Split-frame encoding over both engines (RTX 4070 Ti and up), where the
            // settings ask for it. Otherwise the field stays at the driver's automatic
            // mode, which splits only frames of 2048 lines or more at its two fastest
            // presets: never at the presets used here.
            let mut split_frames = false;
            if this.config.rate_control.split_frame_encoding {
                let engines = query_cap(
                    this.api,
                    this.encoder,
                    codec_guid,
                    _NV_ENC_CAPS::NV_ENC_CAPS_NUM_ENCODER_ENGINES,
                );
                if engines >= 2 {
                    init_params.set_splitEncodeMode(
                        _NV_ENC_SPLIT_ENCODE_MODE::NV_ENC_SPLIT_AUTO_FORCED_MODE as u32,
                    );
                    split_frames = true;
                }
            }

            let init_fn = this
                .api
                .fns
                .nvEncInitializeEncoder
                .context("missing nvEncInitializeEncoder")?;
            check_nv(
                init_fn(this.encoder, init_uninit.as_mut_ptr()),
                "nvEncInitializeEncoder",
            )?;

            // Allocate output bitstream buffer
            let mut bs_uninit = std::mem::MaybeUninit::<NV_ENC_CREATE_BITSTREAM_BUFFER>::zeroed();
            (*bs_uninit.as_mut_ptr()).version = NV_ENC_CREATE_BITSTREAM_BUFFER_VER;
            let create_bs = this
                .api
                .fns
                .nvEncCreateBitstreamBuffer
                .context("missing nvEncCreateBitstreamBuffer")?;
            check_nv(
                create_bs(this.encoder, bs_uninit.as_mut_ptr()),
                "nvEncCreateBitstreamBuffer",
            )?;
            this.bitstream_buf = (*bs_uninit.as_ptr()).bitstreamBuffer;

            // Pre-register the reusable D3D11 textures so encoding has zero per-frame registration cost
            let reg_fn = this
                .api
                .fns
                .nvEncRegisterResource
                .context("missing nvEncRegisterResource")?;
            for tex in pool_textures {
                let mut reg_uninit = std::mem::MaybeUninit::<NV_ENC_REGISTER_RESOURCE>::zeroed();
                let reg = &mut *reg_uninit.as_mut_ptr();
                reg.version = NV_ENC_REGISTER_RESOURCE_VER;
                reg.resourceType = _NV_ENC_INPUT_RESOURCE_TYPE::NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
                reg.width = this.config.width;
                reg.height = this.config.height;
                reg.pitch = 0; // Auto for DirectX ID3D11Texture2D
                reg.resourceToRegister = tex.as_raw();
                reg.bufferFormat = nv_buf_fmt;
                reg.bufferUsage = _NV_ENC_BUFFER_USAGE::NV_ENC_INPUT_IMAGE;
                check_nv(
                    reg_fn(this.encoder, reg_uninit.as_mut_ptr()),
                    "nvEncRegisterResource",
                )?;
                this.registered_pool.push(RegisteredSurface {
                    _texture: tex.clone(),
                    registered_ptr: (*reg_uninit.as_ptr()).registeredResource,
                });
            }

            tracing::info!(
                "NVENC {:?} initialized ({:?} mode: {}, {}, AQ {}{}): {}x{}@{}fps | CQ {} cap {} Mbps | {} | SplitFrame={}",
                this.config.codec,
                this.config.rate_control.encoder_mode,
                preset_name,
                if mode.two_pass { "two passes" } else { "one pass" },
                if mode.spatial_aq { "on" } else { "off" },
                if this.config.rate_control.temporal_aq { " + temporal AQ" } else { "" },
                this.config.width,
                this.config.height,
                this.config.fps,
                this.config.rate_control.cq,
                this.config.rate_control.max_bitrate_kbps / 1000,
                if is_hdr { "HDR10 BT.2020 PQ" } else { "SDR BT.709" },
                split_frames
            );
        }

        Ok(this)
    }

    /// Queries the codec sequence header (AV1 Sequence Header OBU or HEVC VPS+SPS+PPS)
    /// needed for MP4 `av1C` / `hvcC` initialization boxes.
    pub fn sequence_params(&self) -> Result<Vec<u8>> {
        unsafe {
            let mut buf = vec![0u8; 4096];
            let mut out_size = 0u32;
            let mut params_uninit =
                std::mem::MaybeUninit::<NV_ENC_SEQUENCE_PARAM_PAYLOAD>::zeroed();
            let params = &mut *params_uninit.as_mut_ptr();
            params.version = NV_ENC_SEQUENCE_PARAM_PAYLOAD_VER;
            params.inBufferSize = buf.len() as u32;
            params.spsppsBuffer = buf.as_mut_ptr() as *mut c_void;
            params.outSPSPPSPayloadSize = &mut out_size;

            let get_seq = self
                .api
                .fns
                .nvEncGetSequenceParams
                .context("missing nvEncGetSequenceParams")?;
            check_nv(
                get_seq(self.encoder, params_uninit.as_mut_ptr()),
                "nvEncGetSequenceParams",
            )?;
            buf.truncate(out_size as usize);
            Ok(buf)
        }
    }

    /// Encodes one pre-registered GPU surface slot directly on NVENC silicon (zero CPU copy).
    pub fn encode_pool_slot(
        &mut self,
        slot_index: usize,
        pts_us: i64,
        force_idr: bool,
    ) -> Result<EncodedVideoPacket> {
        // The encoder cannot begin before the picture is ready, and behind a demanding game
        // that takes several times as long as the encoding. To know the encoder's own time,
        // this thread does the waiting itself on one frame a second.
        let measured = self.frame_index % self.config.fps.max(2) == 1
            && self.picture_ready.as_ref().is_some_and(PictureReady::wait);
        let t0 = Instant::now();
        let slot = self
            .registered_pool
            .get(slot_index)
            .with_context(|| format!("Invalid NVENC pool slot index {slot_index}"))?;

        unsafe {
            // 1. Map pre-registered D3D11 resource
            let mut map_uninit = std::mem::MaybeUninit::<NV_ENC_MAP_INPUT_RESOURCE>::zeroed();
            let map = &mut *map_uninit.as_mut_ptr();
            map.version = NV_ENC_MAP_INPUT_RESOURCE_VER;
            map.registeredResource = slot.registered_ptr;
            let map_fn = self
                .api
                .fns
                .nvEncMapInputResource
                .context("missing nvEncMapInputResource")?;
            check_nv(
                map_fn(self.encoder, map_uninit.as_mut_ptr()),
                "nvEncMapInputResource",
            )?;
            let mapped_resource = (*map_uninit.as_ptr()).mappedResource;
            let mapped_fmt = (*map_uninit.as_ptr()).mappedBufferFmt;

            let encode_res = (|| -> Result<EncodedVideoPacket> {
                // 2. Encode picture on dedicated NVENC ASIC
                let mut pic_uninit = std::mem::MaybeUninit::<NV_ENC_PIC_PARAMS>::zeroed();
                let pic = &mut *pic_uninit.as_mut_ptr();
                pic.version = NV_ENC_PIC_PARAMS_VER;
                pic.inputWidth = self.config.width;
                pic.inputHeight = self.config.height;
                pic.inputPitch = 0;
                pic.inputBuffer = mapped_resource;
                pic.outputBitstream = self.bitstream_buf;
                pic.bufferFmt = mapped_fmt;
                pic.pictureStruct = _NV_ENC_PIC_STRUCT::NV_ENC_PIC_STRUCT_FRAME;
                pic.inputTimeStamp = pts_us as u64;
                pic.inputDuration = (1_000_000 / self.config.fps.max(1)) as u64;
                pic.frameIdx = self.frame_index;
                if force_idr {
                    pic.encodePicFlags = (_NV_ENC_PIC_FLAGS::NV_ENC_PIC_FLAG_FORCEIDR as u32)
                        | (_NV_ENC_PIC_FLAGS::NV_ENC_PIC_FLAG_OUTPUT_SPSPPS as u32);
                }

                let enc_fn = self
                    .api
                    .fns
                    .nvEncEncodePicture
                    .context("missing nvEncEncodePicture")?;
                check_nv(
                    enc_fn(self.encoder, pic_uninit.as_mut_ptr()),
                    "nvEncEncodePicture",
                )?;

                // 3. Lock & copy compressed elementary bitstream (RAII unlocks even on error)
                let mut lock_uninit = std::mem::MaybeUninit::<NV_ENC_LOCK_BITSTREAM>::zeroed();
                (*lock_uninit.as_mut_ptr()).version = NV_ENC_LOCK_BITSTREAM_VER;
                (*lock_uninit.as_mut_ptr()).outputBitstream = self.bitstream_buf;
                let lock_fn = self
                    .api
                    .fns
                    .nvEncLockBitstream
                    .context("missing nvEncLockBitstream")?;
                check_nv(
                    lock_fn(self.encoder, lock_uninit.as_mut_ptr()),
                    "nvEncLockBitstream",
                )?;
                let lock_guard = BitstreamLockGuard {
                    api: self.api,
                    encoder: self.encoder,
                    bitstream_buf: self.bitstream_buf,
                };
                let lock = &*lock_uninit.as_ptr();
                if lock.bitstreamBufferPtr.is_null() || lock.bitstreamSizeInBytes == 0 {
                    return Err(anyhow!(
                        "nvEncLockBitstream returned empty/null buffer (null={}, bytes={})",
                        lock.bitstreamBufferPtr.is_null(),
                        lock.bitstreamSizeInBytes
                    ));
                }

                let bytes = std::slice::from_raw_parts(
                    lock.bitstreamBufferPtr as *const u8,
                    lock.bitstreamSizeInBytes as usize,
                )
                .to_vec();
                // Since idrPeriod == gopLength, only true IDR frames mark GOP boundaries
                let is_keyframe = lock.pictureType == _NV_ENC_PIC_TYPE::NV_ENC_PIC_TYPE_IDR;
                let out_pts = lock.outputTimeStamp as i64;
                let out_dur = lock.outputDuration as i64;

                drop(lock_guard);
                self.frame_index = self.frame_index.wrapping_add(1);
                if measured {
                    self.encode_time_ms = t0.elapsed().as_secs_f32() * 1000.0;
                }

                Ok(EncodedVideoPacket {
                    data: bytes,
                    pts_us: out_pts,
                    duration_us: out_dur.max(1_000_000 / self.config.fps.max(1) as i64),
                    is_keyframe,
                    encode_time_ms: self.encode_time_ms,
                })
            })();

            // Always unmap input resource back to D3D11
            if let Some(unmap_fn) = self.api.fns.nvEncUnmapInputResource {
                let _ = unmap_fn(self.encoder, mapped_resource);
            }

            encode_res
        }
    }

    pub fn config(&self) -> &NvencSessionConfig {
        &self.config
    }
}

impl Drop for NvencEncoder {
    fn drop(&mut self) {
        unsafe {
            if let Some(unreg) = self.api.fns.nvEncUnregisterResource {
                for slot in &self.registered_pool {
                    let _ = unreg(self.encoder, slot.registered_ptr);
                }
            }
            if !self.bitstream_buf.is_null() {
                if let Some(destroy_bs) = self.api.fns.nvEncDestroyBitstreamBuffer {
                    let _ = destroy_bs(self.encoder, self.bitstream_buf);
                }
            }
            close_session(self.api, self.encoder);
        }
    }
}

fn open_dx11_session(api: &NvencApi, device: &ID3D11Device) -> Result<*mut c_void> {
    unsafe {
        let mut params_uninit =
            std::mem::MaybeUninit::<NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS>::zeroed();
        let params = &mut *params_uninit.as_mut_ptr();
        params.version = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER;
        params.deviceType = _NV_ENC_DEVICE_TYPE::NV_ENC_DEVICE_TYPE_DIRECTX;
        params.device = device.as_raw();
        params.apiVersion = NVENCAPI_VERSION;

        let open_fn = api
            .fns
            .nvEncOpenEncodeSessionEx
            .context("missing nvEncOpenEncodeSessionEx")?;
        let mut encoder: *mut c_void = std::ptr::null_mut();
        let status = open_fn(params_uninit.as_mut_ptr(), &mut encoder);
        if status != _NVENCSTATUS::NV_ENC_SUCCESS {
            // NVIDIA wants what there is of the session closed after a failure as well.
            close_session(api, encoder);
        }
        if status == _NVENCSTATUS::NV_ENC_ERR_INCOMPATIBLE_CLIENT_KEY {
            // The answer when every session the driver allows is taken.
            return Err(anyhow!(EVERY_ENCODER_IS_TAKEN));
        }
        check_nv(status, "nvEncOpenEncodeSessionEx")?;
        Ok(encoder)
    }
}

fn close_session(api: &NvencApi, encoder: *mut c_void) {
    if !encoder.is_null() {
        unsafe {
            if let Some(destroy) = api.fns.nvEncDestroyEncoder {
                let _ = destroy(encoder);
            }
        }
    }
}

unsafe fn query_cap(api: &NvencApi, encoder: *mut c_void, codec_guid: GUID, cap: NV_ENC_CAPS) -> i32 {
    let Some(get_caps) = api.fns.nvEncGetEncodeCaps else {
        return 0;
    };
    let mut param_uninit = std::mem::MaybeUninit::<NV_ENC_CAPS_PARAM>::zeroed();
    let param = &mut *param_uninit.as_mut_ptr();
    param.version = NV_ENC_CAPS_PARAM_VER;
    param.capsToQuery = cap;
    let mut val = 0i32;
    if get_caps(encoder, codec_guid, param_uninit.as_mut_ptr(), &mut val)
        == _NVENCSTATUS::NV_ENC_SUCCESS
    {
        val
    } else {
        0
    }
}

fn apply_rate_control_params(rc: &mut NV_ENC_RC_PARAMS, params: &ResolvedEncodeParams) {
    rc.version = NV_ENC_RC_PARAMS_VER;
    rc.rateControlMode = _NV_ENC_PARAMS_RC_MODE::NV_ENC_PARAMS_RC_VBR;
    rc.targetQuality = params.cq;
    rc.targetQualityLSB = 0;
    rc.averageBitRate = 0; // 0 = pure Constant Quality VBR capped by maxBitRate
    rc.maxBitRate = params.max_bitrate_kbps * 1000;
    rc.vbvBufferSize = params.max_bitrate_kbps * 1000;
    rc.vbvInitialDelay = (params.max_bitrate_kbps * 1000) / 2;
    // Every field the preset may have filled in is set here, so that a mode means the same
    // on every driver.
    let mode = mode_settings(params.encoder_mode);
    rc.multiPass = if mode.two_pass {
        _NV_ENC_MULTI_PASS::NV_ENC_TWO_PASS_QUARTER_RESOLUTION
    } else {
        _NV_ENC_MULTI_PASS::NV_ENC_MULTI_PASS_DISABLED
    };
    rc.set_enableAQ(u32::from(mode.spatial_aq));
    rc.set_aqStrength(if mode.spatial_aq { 8 } else { 0 });

    // Lookahead stays OFF in every mode. With lookahead NVENC buffers input and answers
    // `NV_ENC_ERR_NEED_MORE_INPUT` for the first frames; this session is strictly
    // one-frame-in / one-packet-out and treats any non-success status as fatal, so enabling it
    // tore the encoder down on every frame and the recorder silently captured nothing.
    rc.set_enableLookahead(0);
    rc.lookaheadDepth = 0;
    rc.set_enableTemporalAQ(u32::from(params.temporal_aq));
}

fn check_nv(status: NVENCSTATUS, op: &str) -> Result<()> {
    if status == _NVENCSTATUS::NV_ENC_SUCCESS {
        return Ok(());
    }
    let what = format!("NVENC {op} failed with NVENCSTATUS={status:?}");
    if status == _NVENCSTATUS::NV_ENC_ERR_DEVICE_NOT_EXIST {
        // The graphics device is gone, and another session on it is of no use. The cause is
        // given in Windows' words: that is where the recorder looks for it after any error.
        let gone = windows::core::Error::from_hresult(DXGI_ERROR_DEVICE_REMOVED);
        return Err(anyhow::Error::from(gone).context(what));
    }
    Err(anyhow!(what))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;

    fn sample_session_config(encoder_mode: EncoderMode, temporal_aq: bool) -> NvencSessionConfig {
        NvencSessionConfig {
            width: 3840,
            height: 2160,
            fps: 60,
            codec: VideoCodec::Av110Bit,
            input_format: DXGI_FORMAT_P010,
            color_epoch: ColorSpaceEpoch::SdrRec709,
            rate_control: ResolvedEncodeParams {
                cq: 19,
                max_bitrate_kbps: 65_000,
                avg_bitrate_kbps: 42_250,
                split_frame_encoding: true,
                encoder_mode,
                temporal_aq,
            },
        }
    }

    #[test]
    fn nvenc_session_config_validates_boundaries() {
        let valid = sample_session_config(EncoderMode::Performance, false);
        assert!(valid.validate().is_ok());

        let mut odd_width = valid.clone();
        odd_width.width = 1921;
        assert!(odd_width.validate().is_err());

        let mut too_small = valid.clone();
        too_small.height = 32;
        assert!(too_small.validate().is_err());

        let mut zero_fps = valid.clone();
        zero_fps.fps = 0;
        assert!(zero_fps.validate().is_err());

        let mut too_high_fps = valid.clone();
        too_high_fps.fps = 360;
        assert!(too_high_fps.validate().is_err());

        let mut zero_bitrate = valid;
        zero_bitrate.rate_control.max_bitrate_kbps = 0;
        assert!(zero_bitrate.validate().is_err());
    }

    /// Rate control as a session of this mode gets it, starting from what a preset may
    /// have left switched on.
    fn rate_control_for(encoder_mode: EncoderMode, temporal_aq: bool) -> NV_ENC_RC_PARAMS {
        let mut rc = unsafe { std::mem::MaybeUninit::<NV_ENC_RC_PARAMS>::zeroed().assume_init() };
        rc.multiPass = _NV_ENC_MULTI_PASS::NV_ENC_TWO_PASS_FULL_RESOLUTION;
        rc.set_enableAQ(1);
        rc.set_enableTemporalAQ(1);
        rc.set_enableLookahead(1);
        rc.lookaheadDepth = 16;
        let cfg = sample_session_config(encoder_mode, temporal_aq);
        apply_rate_control_params(&mut rc, &cfg.rate_control);
        rc
    }

    #[test]
    fn performance_mode_asks_for_nothing_that_runs_on_the_cuda_cores() {
        let rc = rate_control_for(EncoderMode::Performance, false);
        assert_eq!(rc.multiPass, _NV_ENC_MULTI_PASS::NV_ENC_MULTI_PASS_DISABLED);
        assert_eq!(rc.enableAQ(), 0);
        assert_eq!(rc.enableTemporalAQ(), 0);
        assert_eq!(rc.enableLookahead(), 0);
        assert_eq!(rc.lookaheadDepth, 0);
        // The bitrate side is the same in both modes.
        assert_eq!(rc.maxBitRate, 65_000_000);
        assert_eq!(rc.targetQuality, 19);

        let settings = mode_settings(EncoderMode::Performance);
        assert_eq!(settings.preset.1, "P4");
        assert_eq!(settings.preset.0, NV_ENC_PRESET_P4_GUID);
        assert_eq!(settings.fallback.0, NV_ENC_PRESET_P3_GUID);
        assert!(!settings.two_pass && !settings.spatial_aq);
    }

    #[test]
    fn quality_mode_is_what_every_session_was_before_the_modes() {
        let rc = rate_control_for(EncoderMode::Quality, false);
        assert_eq!(rc.multiPass, _NV_ENC_MULTI_PASS::NV_ENC_TWO_PASS_QUARTER_RESOLUTION);
        assert_eq!(rc.enableAQ(), 1);
        assert_eq!(rc.aqStrength(), 8);
        assert_eq!(rc.enableTemporalAQ(), 0);
        assert_eq!(rc.maxBitRate, 65_000_000);
        assert_eq!(rc.targetQuality, 19);

        let settings = mode_settings(EncoderMode::Quality);
        assert_eq!(settings.preset.0, NV_ENC_PRESET_P6_GUID);
        assert_eq!(settings.fallback.0, NV_ENC_PRESET_P5_GUID);
        assert!(settings.two_pass && settings.spatial_aq);
    }

    #[test]
    fn temporal_aq_follows_its_switch_and_lookahead_is_never_enabled() {
        let rc_off = rate_control_for(EncoderMode::Quality, false);
        assert_eq!(rc_off.enableLookahead(), 0);
        assert_eq!(rc_off.lookaheadDepth, 0);
        assert_eq!(rc_off.enableTemporalAQ(), 0);

        let rc_on = rate_control_for(EncoderMode::Quality, true);
        // Lookahead would make NVENC return NEED_MORE_INPUT, which this one-in/one-out session
        // cannot handle, so it must stay off even with temporal AQ on.
        assert_eq!(rc_on.enableLookahead(), 0);
        assert_eq!(rc_on.lookaheadDepth, 0);
        assert_eq!(rc_on.enableTemporalAQ(), 1);

        let mut nv12_cfg = sample_session_config(EncoderMode::Performance, false);
        nv12_cfg.input_format = DXGI_FORMAT_NV12;
        assert!(nv12_cfg.validate().is_ok());

        let caps = NvencCapabilities {
            driver_nvenc_version: (13, 1),
            supports_av1_10bit: true,
            supports_hevc_10bit: true,
            supports_split_frame: true,
        };
        assert!(caps.supports_av1_10bit && caps.supports_split_frame);
    }

    #[test]
    fn gop_length_frames_uses_3_second_interval() {
        assert_eq!(DEFAULT_GOP_SECS, 3);
        assert_eq!(gop_length_frames(60), 180);
        assert_eq!(gop_length_frames(120), 360);
        assert_eq!(gop_length_frames(0), 3);
    }

    #[test]
    fn an_encoder_whose_device_is_gone_says_so_like_windows_does() {
        let cause = |status| {
            let e = check_nv(status, "nvEncEncodePicture").expect_err("a failure");
            assert!(e.to_string().contains("nvEncEncodePicture"), "{e}");
            e.downcast_ref::<windows::core::Error>().map(|e| e.code())
        };
        assert_eq!(
            cause(_NVENCSTATUS::NV_ENC_ERR_DEVICE_NOT_EXIST),
            Some(DXGI_ERROR_DEVICE_REMOVED)
        );
        // After any other failure a new session may work.
        assert_eq!(cause(_NVENCSTATUS::NV_ENC_ERR_GENERIC), None);
        assert!(check_nv(_NVENCSTATUS::NV_ENC_SUCCESS, "").is_ok());
    }

    // ---- With the real encoder; skipped where there is none ------------------------

    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_UNORDERED_ACCESS,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1};

    fn device_on(adapter: Option<&IDXGIAdapter>, kind: D3D_DRIVER_TYPE) -> Option<ID3D11Device> {
        let mut device = None;
        unsafe {
            D3D11CreateDevice(
                adapter,
                kind,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
            .ok()?;
        }
        device
    }

    fn nvidia_device() -> Option<ID3D11Device> {
        const NVIDIA: u32 = 0x10DE;
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1().ok()? };
        let adapter = (0..)
            .map_while(|i| unsafe { factory.EnumAdapters(i).ok() })
            .find(|a| unsafe { a.GetDesc() }.is_ok_and(|desc| desc.VendorId == NVIDIA))?;
        device_on(Some(&adapter), D3D_DRIVER_TYPE_UNKNOWN)
    }

    fn texture(device: &ID3D11Device, size: (u32, u32), format: DXGI_FORMAT) -> ID3D11Texture2D {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_UNORDERED_ACCESS | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.expect("texture");
        texture.expect("texture")
    }

    /// A session as the recorder opens it, with its two pictures.
    fn open_session(device: &ID3D11Device) -> Result<(NvencEncoder, [ID3D11Texture2D; 2])> {
        let caps = NvencEncoder::probe_capabilities(device)?;
        let mut config = sample_session_config(EncoderMode::Performance, false);
        (config.width, config.height) = (1920, 1080);
        if !caps.supports_av1_10bit {
            config.codec = VideoCodec::Hevc10Bit;
        }
        let size = (config.width, config.height);
        let pool = [(); 2].map(|()| texture(device, size, DXGI_FORMAT_P010));
        Ok((NvencEncoder::new(device, &pool, config)?, pool))
    }

    #[test]
    fn the_time_of_the_encoder_leaves_out_the_wait_for_the_graphics_card() {
        let Some(device) = nvidia_device() else {
            return eprintln!("skipped: no NVIDIA adapter");
        };
        let (mut encoder, pool) = match open_session(&device) {
            Ok(opened) => opened,
            Err(e) => return eprintln!("skipped: no encoder session here ({e:#})"),
        };
        let first = encoder.encode_pool_slot(0, 0, true).expect("encode");
        assert_eq!(first.encode_time_ms, 0.0, "not measured yet");

        // Ten milliseconds of work for the graphics card before the picture is ready, as
        // behind a demanding game.
        let big = [(); 2].map(|()| texture(&device, (3840, 2160), DXGI_FORMAT_R16G16B16A16_FLOAT));
        unsafe {
            let context = device.GetImmediateContext().expect("context");
            for i in 0..150 {
                context.CopyResource(&big[i % 2], &big[(i + 1) % 2]);
            }
            context.CopyResource(&pool[0], &pool[1]);
        }
        let started = Instant::now();
        let second = encoder.encode_pool_slot(0, 16_667, false).expect("encode");
        let whole_ms = started.elapsed().as_secs_f32() * 1000.0;
        let encode_ms = second.encode_time_ms;
        eprintln!("the encoder took {encode_ms:.2} ms of the {whole_ms:.2} ms the call took");
        assert!(encode_ms > 0.0 && encode_ms < whole_ms / 2.0);

        let third = encoder.encode_pool_slot(0, 33_333, false).expect("encode");
        assert_eq!(third.encode_time_ms, encode_ms, "measured once a second only");
    }

    /// After a lost graphics device everything is made anew, maybe many times before it works.
    /// A driver allows only so many sessions at a time: one that was not closed would be missed.
    #[test]
    fn devices_and_sessions_can_be_made_anew_any_number_of_times() {
        let software = device_on(None, D3D_DRIVER_TYPE_WARP);
        for round in 0..20 {
            let Some(device) = nvidia_device() else {
                return eprintln!("skipped: no NVIDIA adapter");
            };
            match open_session(&device) {
                Ok((mut encoder, _pool)) => {
                    encoder.encode_pool_slot(0, 0, true).expect("encode");
                }
                Err(e) if round == 0 => {
                    return eprintln!("skipped: no encoder session here ({e:#})");
                }
                Err(e) => panic!("round {round}: {e:#}"),
            }
            // Refused sessions leave nothing behind either.
            if let Some(software) = &software {
                assert!(NvencEncoder::probe_capabilities(software).is_err());
            }
        }
    }
}
