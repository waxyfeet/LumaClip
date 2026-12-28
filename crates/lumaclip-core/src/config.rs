use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Capture engine priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMode {
    /// The game and nothing else, also when another program is in front of it: the picture of
    /// its window (Windows.Graphics.Capture), or of the monitor while that costs the game less
    /// and only the game can be seen there ([`VideoConfig::always_the_window`]).
    WgcGameWindow,
    /// Full monitor DXGI Output5 Desktop Duplication.
    DxgiMonitor,
}

impl Default for CaptureMode {
    fn default() -> Self {
        Self::WgcGameWindow
    }
}

/// Target capture resolution. Preserves ultrawide aspect ratios by scaling height.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionPreset {
    Native,
    P1080,
    P1440,
    P2160,
}

impl Default for ResolutionPreset {
    fn default() -> Self {
        Self::Native
    }
}

impl ResolutionPreset {
    /// Computes even-aligned `(out_width, out_height)` preserving source aspect ratio.
    /// Never upscales beyond source dimensions.
    pub fn resolve_dimensions(self, src_w: u32, src_h: u32) -> (u32, u32) {
        let target_h = match self {
            Self::Native => src_h,
            Self::P1080 => 1080,
            Self::P1440 => 1440,
            Self::P2160 => 2160,
        };

        if src_h <= target_h || src_h == 0 || src_w == 0 {
            return (align_even(src_w), align_even(src_h));
        }

        let aspect = src_w as f64 / src_h as f64;
        let out_h = align_even(target_h);
        let out_w = align_even((out_h as f64 * aspect).round() as u32);
        (out_w.max(2), out_h.max(2))
    }
}

fn align_even(v: u32) -> u32 {
    (v & !1).max(2)
}

/// Hardware video codec targeting NVIDIA RTX 40-series and above.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    /// RTX 40/50-series AV1 10-bit (P010 input for both HDR and SDR). Default.
    Av110Bit,
    /// HEVC Main10 10-bit (P010 input) optional toggle for legacy editor compatibility.
    Hevc10Bit,
}

impl Default for VideoCodec {
    fn default() -> Self {
        Self::Av110Bit
    }
}

/// NVENC CQ-VBR quality tier calibrated for RTX 40-series+ AV1/HEVC 10-bit.
///
/// Every tier is a quality target (CQ) with a bitrate limit: the encoder spends what the
/// target needs and never more than the limit. In a busy game the limit is what decides
/// the file size, so the tiers are steps of that limit; at 1440p60 AV1 they are 14, 20, 35
/// and 70 Mbps (see [`VideoConfig::resolve_encode_params`] for the other sizes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityTier {
    /// The smallest files: CQ 30.
    Compact,
    /// The default, between sharpness and file size: CQ 26.
    #[serde(alias = "sweet_spot")]
    Balanced,
    /// The step above Balanced, shown as "High": CQ 20. (The name is the one the settings
    /// file has always used.)
    Archival,
    /// The top step, about twice the limit of `Archival`: CQ 18. For footage that will be
    /// edited or re-encoded later (an upload site re-encodes everything), where the extra
    /// bitrate survives the second encode. A version of LumaClip from before this tier
    /// (1.0.1 and older) cannot read a settings file that names it: it takes the file for
    /// damaged, keeps a copy and starts again from the defaults.
    Maximum,
    /// User-defined CQ and Max Bitrate cap.
    Custom,
}

impl Default for QualityTier {
    fn default() -> Self {
        Self::Balanced
    }
}

/// How hard the video encoder works on each frame. This is a different dial from the
/// bitrate ([`QualityTier`]): the bitrate limit caps the file size, this decides what
/// recording costs the game and how well each megabit is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderMode {
    /// One pass per frame on the GPU's video encoder and nothing besides it: no first
    /// pass, no adaptive quantization. NVIDIA runs those on the CUDA cores, which the game
    /// renders on too, and the first pass takes video memory of its own.
    #[default]
    Performance,
    /// What LumaClip did up to 1.1.0: a slower preset, a first pass at quarter size and
    /// adaptive quantization. Sharper within the same bitrate limit, and it takes GPU time
    /// and video memory from the game. Settings shows it as "Sharper Recording".
    Quality,
}

/// Effective NVENC rate-control parameters resolved for a given output size/fps/codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedEncodeParams {
    pub cq: u8,
    pub max_bitrate_kbps: u32,
    pub avg_bitrate_kbps: u32,
    pub split_frame_encoding: bool,
    /// See [`EncoderMode`]; the encoder takes its preset, passes and adaptive quantization
    /// from it.
    pub encoder_mode: EncoderMode,
    /// Temporal adaptive quantization, the heaviest of the CUDA features: only in
    /// [`EncoderMode::Quality`], and only when the user asked for it.
    pub temporal_aq: bool,
}

/// In [`EncoderMode::Performance`] a frame is split over both encoder engines only when
/// one engine may not keep up: above this many pixels a second. NVIDIA measured about
/// 1,000 million a second for one engine at a mid preset (RTX 4090, AV1), and splitting
/// costs a little picture quality, so it stays off below 60% of that. For a 16:9 picture
/// it starts above 72 FPS at 4K and above 162 FPS at 1440p; a 32:9 picture has twice the
/// pixels and is split at half those rates (5120x1440 above 81 FPS, 7680x2160 above 36).
const PERFORMANCE_SPLIT_FRAME_PIXELS_PER_SEC: u64 = 600_000_000;

/// Where rolling replay GOPs live before you hit Save Replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RingStorageMode {
    /// Pre-allocated circular file (`ring.luma`) written on background I/O thread.
    /// Keeps daemon RAM flat at ~20 MB regardless of replay duration.
    DiskCircular,
    /// Pure in-memory RAM ring buffer (zero disk writes, higher RAM usage).
    RamOnly,
}

impl Default for RingStorageMode {
    fn default() -> Self {
        Self::DiskCircular
    }
}

/// Reads the quality step, taking Balanced for a name this version does not know (a step
/// added by a later version, a hand edit). Failing here would make the whole settings file
/// count as damaged, and every setting in it would be replaced by its default.
fn quality_tier_or_balanced<'de, D>(deserializer: D) -> Result<QualityTier, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Lenient {
        Known(QualityTier),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Lenient::deserialize(deserializer)? {
        Lenient::Known(tier) => tier,
        Lenient::Other(_) => {
            tracing::warn!("The settings name a recording quality this version does not know; using Balanced");
            QualityTier::Balanced
        }
    })
}

/// Reads the encoder mode the same forgiving way: a name this version does not know
/// becomes the default instead of making the whole settings file count as damaged.
fn encoder_mode_or_default<'de, D>(deserializer: D) -> Result<EncoderMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Lenient {
        Known(EncoderMode),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Lenient::deserialize(deserializer)? {
        Lenient::Known(mode) => mode,
        Lenient::Other(_) => {
            tracing::warn!("The settings name an encoder mode this version does not know; using Performance");
            EncoderMode::default()
        }
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoConfig {
    pub capture_mode: CaptureMode,
    /// With [`CaptureMode::WgcGameWindow`]: take the game's window all the time, also while the
    /// monitor shows the same and costs the game less. A field of its own because an older
    /// LumaClip ignores it; a third capture mode would make it take the file for damaged.
    #[serde(default)]
    pub always_the_window: bool,
    pub resolution: ResolutionPreset,
    pub fps: u32,
    pub codec: VideoCodec,
    #[serde(deserialize_with = "quality_tier_or_balanced")]
    pub quality_tier: QualityTier,
    pub custom_cq: u8,
    pub custom_max_bitrate_mbps: u32,
    /// See [`EncoderMode`]. A settings file from before this setting has none and gets
    /// `Performance`; an older LumaClip ignores it.
    #[serde(default, deserialize_with = "encoder_mode_or_default")]
    pub encoder_mode: EncoderMode,
    /// `false` turns Temporal AQ on, in [`EncoderMode::Quality`] only (the name is the one
    /// the settings file has always used; the Settings window shows it as "Temporal AQ").
    /// In that mode two-pass and adaptive quantization already run on the CUDA cores, so
    /// `true` does not keep the encoder off them: only `Performance` does. (Lookahead is
    /// always off: the synchronous encode session cannot consume its delayed output.)
    pub zero_cuda_contention: bool,
    /// Lets a frame be split over both encoder engines (RTX 4070 Ti / 4080 / 4090 / 5080 /
    /// 5090). In `Quality` every frame of 1440 lines or more is split, as before; in
    /// `Performance` only where one engine may not keep up.
    pub dual_nvenc_split_frame: bool,
    /// Use 10-bit P010 even for SDR capture (eliminates dark banding + ~10% better AV1 compression).
    pub ten_bit_sdr: bool,
    pub capture_cursor: bool,
    /// Which monitor Full Monitor capture records: its place in Windows' list. Only the
    /// fallback since [`Self::monitor_id`]: the place changes when a monitor is added,
    /// removed or switched off.
    pub monitor_index: u32,
    /// The monitor itself, by the device path Windows gives it (`None`: chosen by an
    /// earlier version, or never chosen). An older LumaClip ignores it.
    #[serde(default)]
    pub monitor_id: Option<String>,
    /// Opt-in desktop/non-game recording. Defaults to `false` (Game-Only Standby by default).
    #[serde(default)]
    pub allow_desktop_recording: bool,
    /// User-ignored non-game executables excluded from automatic game detection.
    #[serde(default)]
    pub ignored_game_executables: Vec<String>,
    /// Executables the user says ARE games. They are recorded even when automatic detection
    /// would reject them (built on Qt/Electron/CEF, windowed outside a known library folder,
    /// installed under a folder named `Windows`, ...). The ignore list and Privacy Guard win.
    #[serde(default)]
    pub forced_game_executables: Vec<String>,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            capture_mode: CaptureMode::WgcGameWindow,
            always_the_window: false,
            resolution: ResolutionPreset::Native,
            fps: 60,
            codec: VideoCodec::Av110Bit,
            quality_tier: QualityTier::Balanced,
            custom_cq: 26,
            custom_max_bitrate_mbps: 32,
            encoder_mode: EncoderMode::Performance,
            zero_cuda_contention: true,
            dual_nvenc_split_frame: true,
            ten_bit_sdr: true,
            capture_cursor: false,
            monitor_index: 0,
            monitor_id: None,
            allow_desktop_recording: false,
            ignored_game_executables: Vec::new(),
            forced_game_executables: Vec::new(),
        }
    }
}

impl VideoConfig {
    /// Resolves optimal RTX 40-series+ CQ-VBR parameters based on actual output height & FPS.
    /// The bitrate follows the height, as the picture sizes in Settings do; whether a frame
    /// is split over both encoders follows the real number of pixels, so the width is
    /// needed too (an ultrawide picture has up to twice the pixels of a 16:9 one).
    pub fn resolve_encode_params(&self, out_w: u32, out_h: u32) -> ResolvedEncodeParams {
        let is_high_fps = self.fps >= 100;
        let hevc_multiplier = match self.codec {
            VideoCodec::Av110Bit => 1.0_f32,
            VideoCodec::Hevc10Bit => 1.30_f32,
        };

        let (cq, base_max_mbps) = match self.quality_tier {
            QualityTier::Compact => {
                let cap = if out_h >= 2000 {
                    if is_high_fps { 33 } else { 22 }
                } else if out_h >= 1350 {
                    if is_high_fps { 21 } else { 14 }
                } else if is_high_fps {
                    12
                } else {
                    8
                };
                (30u8, cap)
            }
            QualityTier::Balanced => {
                let cap = if out_h >= 2000 {
                    if is_high_fps { 48 } else { 32 }
                } else if out_h >= 1350 {
                    if is_high_fps { 30 } else { 20 }
                } else if is_high_fps {
                    18
                } else {
                    12
                };
                (26u8, cap)
            }
            QualityTier::Archival => {
                let cap = if out_h >= 2000 {
                    if is_high_fps { 82 } else { 55 }
                } else if out_h >= 1350 {
                    if is_high_fps { 52 } else { 35 }
                } else if is_high_fps {
                    33
                } else {
                    22
                };
                (20u8, cap)
            }
            QualityTier::Maximum => {
                // No level or tier is set for the encoder; NVENC chooses. Tried once on
                // an RTX 4080: AV1 is written as "no level limit" at every bitrate, and
                // HEVC as High tier, level 5.2, at the largest value here with its 1.3
                // (182 Mbps). The largest AV1 value stays under 160 Mbps, where AV1's Main
                // tier ends (level 6.2).
                let cap = if out_h >= 2000 {
                    if is_high_fps { 140 } else { 100 }
                } else if out_h >= 1350 {
                    if is_high_fps { 100 } else { 70 }
                } else if is_high_fps {
                    65
                } else {
                    45
                };
                (18u8, cap)
            }
            QualityTier::Custom => (
                self.custom_cq.clamp(12, 40),
                self.custom_max_bitrate_mbps.clamp(5, 200),
            ),
        };

        let max_bitrate_kbps =
            ((base_max_mbps as f32 * hevc_multiplier).round() as u32) * 1000;
        // Average bitrate target sits at ~65% of max cap under CQ-VBR; NVENC primarily obeys `cq`.
        let avg_bitrate_kbps = (max_bitrate_kbps * 65) / 100;

        ResolvedEncodeParams {
            cq,
            max_bitrate_kbps,
            avg_bitrate_kbps,
            split_frame_encoding: self.split_frame_wanted(out_w, out_h),
            encoder_mode: self.encoder_mode,
            temporal_aq: self.encoder_mode == EncoderMode::Quality && !self.zero_cuda_contention,
        }
    }

    /// Whether a frame of `out_w` x `out_h` is to be split over both encoder engines (the
    /// encoder still checks that the card has two). Never below 1440 lines, as before.
    fn split_frame_wanted(&self, out_w: u32, out_h: u32) -> bool {
        if !self.dual_nvenc_split_frame || out_h < 1440 {
            return false;
        }
        match self.encoder_mode {
            EncoderMode::Quality => true,
            EncoderMode::Performance => {
                u64::from(out_w) * u64::from(out_h) * u64::from(self.fps)
                    > PERFORMANCE_SPLIT_FRAME_PIXELS_PER_SEC
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioConfig {
    pub capture_game_track: bool,
    pub capture_voice_track: bool,
    pub capture_mic_track: bool,
    pub capture_other_desktop_track: bool,
    /// Voice chat executables whose root process tree is captured on Track 2.
    pub voice_app_executables: Vec<String>,
    /// Selected WASAPI microphone device ID (`None` = system default communications/capture mic).
    pub mic_device_id: Option<String>,
    pub aac_bitrate_kbps: u32,
    pub auto_highlight_audio_spikes: bool,
    pub spike_threshold_db: f32,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            capture_game_track: true,
            capture_voice_track: true,
            capture_mic_track: true,
            capture_other_desktop_track: false,
            voice_app_executables: vec![
                "Discord.exe".into(),
                "DiscordPTB.exe".into(),
                "DiscordCanary.exe".into(),
                "ts3client_win64.exe".into(),
                "TeamSpeak.exe".into(),
            ],
            mic_device_id: None,
            aac_bitrate_kbps: 192,
            auto_highlight_audio_spikes: true,
            spike_threshold_db: -6.0,
        }
    }
}

impl AudioConfig {
    /// The bitrate a sound track really has: the encoder and the file both go by this.
    pub fn track_kbps(&self) -> u32 {
        nearest_aac_kbps(self.aac_bitrate_kbps)
    }
}

/// The bitrate Windows' AAC encoder uses when it is asked for this one. It knows four; more
/// than that (256 and 320 used to be offered) means the best of them.
pub fn nearest_aac_kbps(asked_kbps: u32) -> u32 {
    match asked_kbps {
        0..=112 => 96,
        113..=144 => 128,
        145..=176 => 160,
        _ => 192,
    }
}

/// Whether an entry in a list of programs means the program with this file name, whatever
/// way it was written: `1password`, `1Password.exe`, `"C:\Program Files\1Password\1Password.exe"`.
/// Of a whole path only the file name counts.
pub fn names_program(entry: &str, exe_name: &str) -> bool {
    fn bare_name(text: &str) -> &str {
        let text = text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '\u{201C}' | '\u{201D}'));
        let file = text.rsplit(['\\', '/']).next().unwrap_or(text);
        match file.len().checked_sub(4).and_then(|at| file.split_at_checked(at)) {
            Some((name, ending)) if ending.eq_ignore_ascii_case(".exe") => name,
            _ => file,
        }
    }
    let (entry, exe_name) = (bare_name(entry), bare_name(exe_name));
    !entry.is_empty()
        && entry
            .chars()
            .flat_map(char::to_lowercase)
            .eq(exe_name.chars().flat_map(char::to_lowercase))
}

pub const MIN_REPLAY_DURATION_SECS: u32 = 15;
pub const MAX_REPLAY_DURATION_SECS: u32 = 1200; // 20 minutes
/// The storage limit of a computer that has no clips yet.
pub const USUAL_STORAGE_LIMIT_GB: u32 = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BufferConfig {
    pub storage_mode: RingStorageMode,
    /// Replay duration saved when pressing Save Replay (seconds).
    pub replay_duration_secs: u32,
    /// Custom directory for `ring.luma` circular scratch file (`None` = LocalAppData cache).
    pub ring_dir: Option<PathBuf>,
    /// Output folder where saved `.mp4` clips are written.
    pub clips_dir: PathBuf,
    /// The most that clips without a star may take on the drive of `clips_dir`, in GB
    /// (`0` = no limit).
    pub max_unstarred_storage_gb: u32,
}

impl BufferConfig {
    pub fn with_default_clips_dir(clips_dir: PathBuf) -> Self {
        Self {
            storage_mode: RingStorageMode::DiskCircular,
            replay_duration_secs: 120,
            ring_dir: None,
            clips_dir,
            max_unstarred_storage_gb: USUAL_STORAGE_LIMIT_GB,
        }
    }

    /// Estimates the pre-allocated `ring.luma` footprint in bytes for a given replay duration
    /// and maximum video bitrate (matching `lumaclip_buffer::ring` capacity sizing).
    pub fn estimate_ring_bytes(duration_secs: u32, max_bitrate_kbps: u32) -> u64 {
        let secs = duration_secs.clamp(MIN_REPLAY_DURATION_SECS, MAX_REPLAY_DURATION_SECS) as u64;
        let est_bytes = secs.saturating_mul((max_bitrate_kbps as u64 + 1024) * 1000 / 8);
        ((est_bytes.saturating_mul(135)) / 100).max(64 * 1024 * 1024)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HotkeyConfig {
    pub save_replay: String,
    pub drop_marker: String,
    pub toggle_manual_record: String,
    #[serde(default)]
    pub toggle_replay: Option<String>,
    /// Saves a picture of the frame being captured. A settings file written before
    /// screenshots existed has no entry and gets none: an update must not take a key
    /// combination the user never chose. New installs start with [`Self::default`].
    #[serde(default)]
    pub take_screenshot: Option<String>,
    /// Saves the last 30 seconds instead of the whole replay. Nobody has this key until
    /// they set one, new installs included: it is a second key to learn.
    #[serde(default)]
    pub save_last_30: Option<String>,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            save_replay: "Alt+F10".into(),
            drop_marker: "Alt+F9".into(),
            toggle_manual_record: "Alt+F8".into(),
            toggle_replay: None,
            take_screenshot: Some("Alt+F1".into()),
            save_last_30: None,
        }
    }
}

/// The sounds LumaClip makes for a save: one when the key is pressed, one when the clip is
/// safe on the disk, and one when there was nothing to save. They are played on the
/// default output device, so they are not in the game's own sound track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundConfig {
    pub enabled: bool,
    /// 0 to 100.
    pub volume: u8,
}

impl Default for SoundConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            volume: 60,
        }
    }
}

/// How screenshots are saved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenshotConfig {
    /// For a screenshot taken in HDR: also keep the untouched capture as a JPEG XR file
    /// next to the PNG.
    pub keep_hdr_original: bool,
}

impl Default for ScreenshotConfig {
    fn default() -> Self {
        Self {
            keep_hdr_original: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivacyGuardConfig {
    pub enabled: bool,
    pub blocked_executables: Vec<String>,
    pub blocked_title_substrings: Vec<String>,
}

impl Default for PrivacyGuardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            blocked_executables: vec![
                "1Password.exe".into(),
                "Bitwarden.exe".into(),
                "KeePass.exe".into(),
                "KeePassXC.exe".into(),
            ],
            blocked_title_substrings: vec![
                "InPrivate".into(),
                "Incognito".into(),
                // Firefox: "... - Mozilla Firefox Private Browsing"
                "Private Browsing".into(),
                "1Password".into(),
                "Bitwarden".into(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameProfileOverride {
    pub resolution: Option<ResolutionPreset>,
    pub fps: Option<u32>,
    pub replay_duration_secs: Option<u32>,
    pub capture_mode: Option<CaptureMode>,
    pub capture_cursor: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadConfig {
    pub discord_webhooks: Vec<DiscordWebhookTarget>,
    pub default_discord_limit_mb: u32,
    pub default_discord_use_av1: bool,
}

impl Default for UploadConfig {
    fn default() -> Self {
        Self {
            discord_webhooks: Vec::new(),
            // What Discord takes from everybody since August 2026. Settings from before
            // keep the limit they name.
            default_discord_limit_mb: 20,
            default_discord_use_av1: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscordWebhookTarget {
    pub id: String,
    pub name: String,
    /// Stored in Windows Credential Manager under key `discord_webhook_<id>` under service `"LumaClip"`.
    pub has_secret: bool,
}

fn default_true() -> bool {
    true
}

/// How hard an SDR export is compressed. The exporter turns this into an encoder quality
/// target and a share of the bitrate ceiling it takes from the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportQuality {
    Smaller,
    #[default]
    Balanced,
    Best,
}

/// The video format of an SDR export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportCodec {
    /// H.264, the one that plays everywhere (AV1 or HEVC when the picture is too large for it).
    #[default]
    Auto,
    H264,
    Hevc,
    Av1,
}

/// The Export tab's choices for an SDR export.
///
/// An export request without them (clips saved to the Library) is encoded as before these
/// existed: one fixed quality at every size, the picture and the frame rate of the source,
/// and a bitrate ceiling that does not look at the source.
///
/// The last choices made by hand are kept in the settings ([`AppConfig::export_choices`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OutputOptions {
    #[serde(default)]
    pub quality: ExportQuality,
    #[serde(default)]
    pub codec: ExportCodec,
    /// Scale the picture down to this height if it is taller (the exporter never goes below
    /// 720). `None`: keep the size.
    #[serde(default)]
    pub max_height: Option<u32>,
    /// Reduce the frame rate to this if it is higher. `None`: keep it.
    #[serde(default)]
    pub max_fps: Option<u32>,
}

impl OutputOptions {
    /// The same choices with a height or frame-rate limit that no export could mean
    /// removed, so that nothing absurd is written to the settings file.
    pub fn sanitized(self) -> Self {
        Self {
            max_height: self.max_height.filter(|h| (720..=4320).contains(h)),
            max_fps: self.max_fps.filter(|f| (24..=240).contains(f)),
            ..self
        }
    }
}

/// Reads the remembered export choices, falling back to the defaults when they cannot be
/// understood (a value written by a newer version, a hand edit). They are a convenience:
/// failing here would make the whole settings file count as damaged.
fn export_choices_or_default<'de, D>(deserializer: D) -> Result<OutputOptions, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Lenient {
        Understood(OutputOptions),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Lenient::deserialize(deserializer)? {
        Lenient::Understood(choices) => choices,
        Lenient::Other(_) => OutputOptions::default(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub video: VideoConfig,
    pub audio: AudioConfig,
    pub buffer: BufferConfig,
    pub hotkeys: HotkeyConfig,
    #[serde(default)]
    pub screenshots: ScreenshotConfig,
    #[serde(default)]
    pub sounds: SoundConfig,
    pub privacy: PrivacyGuardConfig,
    pub upload: UploadConfig,
    /// What the Export tab starts with: the choices last made there by hand.
    #[serde(default, deserialize_with = "export_choices_or_default")]
    pub export_choices: OutputOptions,
    pub ffmpeg_path: Option<PathBuf>,
    pub start_with_windows: bool,
    pub show_save_toast: bool,
    #[serde(default = "default_true")]
    pub replay_enabled: bool,
    #[serde(default)]
    pub onboarding_completed: bool,
    pub game_profiles: HashMap<String, GameProfileOverride>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let clips_dir = directories::UserDirs::new()
            .and_then(|u| u.video_dir().map(|p| p.join("LumaClip")))
            .unwrap_or_else(|| PathBuf::from("Clips"));
        Self::default_with_clips_dir(clips_dir)
    }
}

/// Held for every write of the settings file by this process, and across the read and the
/// write of a change made on top of what is on disk ([`AppConfig::update_on_disk`]).
/// Without it a whole-settings save landing between that read and that write was undone.
static CONFIG_FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn config_file_guard() -> std::sync::MutexGuard<'static, ()> {
    // A panic while the lock was held does not make the file any less writable.
    CONFIG_FILE_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Result of [`AppConfig::load_or_recover`].
#[derive(Debug, Clone)]
pub struct ConfigLoad {
    pub config: AppConfig,
    /// Human-readable notes about problems that were worked around while loading.
    pub notes: Vec<String>,
    /// `true` when a damaged `config.toml` was replaced with defaults.
    pub config_was_reset: bool,
    /// Nobody has chosen these settings: there was no file, or a damaged one. They have no
    /// storage limit until somebody has looked whether there are clips.
    pub is_new: bool,
}

impl AppConfig {
    /// For a settings file that is not there, or no longer. Without a storage limit: this
    /// may be a computer full of clips, and a limit that nobody chose must not delete any.
    fn for_a_new_file(clips_dir: PathBuf) -> Self {
        let mut cfg = Self::default_with_clips_dir(clips_dir);
        cfg.buffer.max_unstarred_storage_gb = 0;
        cfg
    }

    pub fn default_with_clips_dir(clips_dir: PathBuf) -> Self {
        Self {
            video: VideoConfig::default(),
            audio: AudioConfig::default(),
            buffer: BufferConfig::with_default_clips_dir(clips_dir),
            hotkeys: HotkeyConfig::default(),
            screenshots: ScreenshotConfig::default(),
            sounds: SoundConfig::default(),
            privacy: PrivacyGuardConfig::default(),
            upload: UploadConfig::default(),
            export_choices: OutputOptions::default(),
            ffmpeg_path: None,
            start_with_windows: false,
            show_save_toast: true,
            replay_enabled: true,
            onboarding_completed: false,
            game_profiles: HashMap::new(),
        }
    }

    /// Loads the config for normal use (called by every Studio command).
    ///
    /// An unavailable clips folder is tolerated (external/network drive unplugged) so the app
    /// keeps working and the folder can be changed. A config that cannot be parsed is an error
    /// here and is never modified: only [`Self::load_or_recover`], which runs once at startup
    /// and tells the user, may replace a damaged file.
    pub fn load_or_create(path: &Path, default_clips_dir: PathBuf) -> Result<Self> {
        let config = if path.exists() {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read config at {}", path.display()))?;
            toml::from_str::<Self>(&text)
                .with_context(|| format!("Failed to parse config at {}", path.display()))?
        } else {
            let cfg = Self::for_a_new_file(default_clips_dir);
            cfg.save(path)?;
            cfg
        };
        if let Err(e) = std::fs::create_dir_all(&config.buffer.clips_dir) {
            tracing::debug!(
                "Clips folder {} is not available ({e})",
                config.buffer.clips_dir.display()
            );
        }
        Ok(config)
    }

    /// Startup variant of [`Self::load_or_create`] that also recovers from a damaged
    /// `config.toml` (unparseable or not valid UTF-8): the file is preserved as
    /// `config.toml.corrupt-<timestamp>` and defaults are written in its place. If the damaged
    /// file cannot be preserved it is left untouched and an error is returned.
    ///
    /// Anything worth telling the user is returned in [`ConfigLoad::notes`].
    pub fn load_or_recover(path: &Path, default_clips_dir: PathBuf) -> Result<ConfigLoad> {
        let mut notes = Vec::new();
        let mut config_was_reset = false;
        let mut is_new = false;

        let config = if path.exists() {
            let bytes = std::fs::read(path)
                .with_context(|| format!("Failed to read config at {}", path.display()))?;
            let parsed = std::str::from_utf8(&bytes)
                .map_err(|e| e.to_string())
                .and_then(|text| toml::from_str::<Self>(text).map_err(|e| e.to_string()));
            match parsed {
                Ok(cfg) => cfg,
                Err(parse_err) => {
                    let backup = path.with_extension(format!(
                        "toml.corrupt-{}",
                        chrono::Utc::now().format("%Y%m%d-%H%M%S")
                    ));
                    // Preserve the damaged file first; never overwrite it without a copy.
                    if std::fs::rename(path, &backup).is_err() {
                        std::fs::copy(path, &backup).with_context(|| {
                            format!(
                                "Config at {} is damaged ({parse_err}) and could not be backed up to {}",
                                path.display(),
                                backup.display()
                            )
                        })?;
                    }
                    tracing::error!(
                        "Config at {} is damaged ({parse_err}); starting from defaults. Old file kept at {}",
                        path.display(),
                        backup.display()
                    );
                    notes.push(format!(
                        "Your LumaClip settings file was damaged and has been reset to defaults. A copy of the old file was kept at {}.",
                        backup.display()
                    ));
                    config_was_reset = true;
                    is_new = true;
                    let cfg = Self::for_a_new_file(default_clips_dir);
                    cfg.save(path)?;
                    cfg
                }
            }
        } else {
            is_new = true;
            let cfg = Self::for_a_new_file(default_clips_dir);
            cfg.save(path)?;
            cfg
        };

        if let Err(e) = std::fs::create_dir_all(&config.buffer.clips_dir) {
            tracing::warn!(
                "Clips folder {} is not available ({e}); continuing so it can be changed in Settings",
                config.buffer.clips_dir.display()
            );
            notes.push(format!(
                "Your clips folder {} is not available right now ({e}). Reconnect the drive or pick another folder in Settings; clips cannot be saved until then.",
                config.buffer.clips_dir.display()
            ));
        }

        Ok(ConfigLoad {
            config,
            notes,
            config_was_reset,
            is_new,
        })
    }

    /// Refuses a folder or file setting that is not a full path. A relative one means a
    /// different place depending on where LumaClip was started from: clips would land in
    /// the install folder, or in System32 when Windows starts LumaClip at sign-in.
    ///
    /// Only settings that differ from `current` are checked, so a settings file that
    /// already holds such a value can still be saved with other changes.
    pub fn check_changed_paths(&self, current: &AppConfig) -> Result<()> {
        fn check(what: &str, example: &str, path: &Path) -> Result<()> {
            if path.as_os_str().is_empty() {
                anyhow::bail!("{what} is empty.");
            }
            if !path.is_absolute() {
                anyhow::bail!(
                    "{what} must be a full path such as {example}, without quotes, not \"{}\".",
                    path.display()
                );
            }
            Ok(())
        }
        if self.buffer.clips_dir != current.buffer.clips_dir {
            check("The clips folder", r"D:\Videos\LumaClip", &self.buffer.clips_dir)?;
        }
        if self.buffer.ring_dir != current.buffer.ring_dir {
            if let Some(dir) = self.buffer.ring_dir.as_deref() {
                check("The replay folder", r"D:\LumaClip Replay", dir)?;
            }
        }
        if self.ffmpeg_path != current.ffmpeg_path {
            if let Some(file) = self.ffmpeg_path.as_deref() {
                check("The FFmpeg location", r"C:\ffmpeg\bin\ffmpeg.exe", file)?;
            }
        }
        Ok(())
    }

    /// Changes the settings as they are on disk and saves the result, with no other save by
    /// this process in between. `change` returns whether it changed anything; an unchanged
    /// file is not rewritten. Returns the settings now on disk.
    ///
    /// This is how one setting is written without rewriting the others from a copy that may
    /// be out of date. A caller that also keeps the settings in memory changes its copy
    /// FIRST: a whole-settings save made from memory, before or after this call, then
    /// carries the change too. A missing file is created from the defaults. A file that
    /// cannot be parsed is an error and is left as it is.
    pub fn update_on_disk(
        path: &Path,
        default_clips_dir: PathBuf,
        change: impl FnOnce(&mut Self) -> bool,
    ) -> Result<Self> {
        let _guard = config_file_guard();
        // Read directly: the usual loader also looks at the clips folder, which can take
        // seconds on an unreachable network drive, and the lock is held meanwhile.
        let (mut on_disk, existed) = match std::fs::read_to_string(path) {
            Ok(text) => (
                toml::from_str::<Self>(&text)
                    .with_context(|| format!("Failed to parse config at {}", path.display()))?,
                true,
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (Self::for_a_new_file(default_clips_dir), false)
            }
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("Failed to read config at {}", path.display()))
            }
        };
        if change(&mut on_disk) || !existed {
            on_disk.save_unlocked(path)?;
        }
        Ok(on_disk)
    }

    /// Writes `choices` as the Export tab's starting point, on top of what is on disk, and
    /// returns what was written. Only this setting changes: a whole-config write from the
    /// editor would also rewrite settings changed elsewhere since the editor opened.
    pub fn remember_export_choices(
        path: &Path,
        default_clips_dir: PathBuf,
        choices: OutputOptions,
    ) -> Result<OutputOptions> {
        let choices = choices.sanitized();
        Self::update_on_disk(path, default_clips_dir, |cfg| {
            let changed = cfg.export_choices != choices;
            cfg.export_choices = choices;
            changed
        })?;
        Ok(choices)
    }

    /// Writes the whole settings file. Waits for any other write by this process.
    pub fn save(&self, path: &Path) -> Result<()> {
        let _guard = config_file_guard();
        self.save_unlocked(path)
    }

    fn save_unlocked(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self).context("Failed to serialize config")?;
        let tmp_path = path.with_extension(format!("toml.{}.tmp", uuid::Uuid::new_v4().simple()));
        // Write and fsync a temp file first. If that fails (typically a full drive) the live
        // config is left untouched: truncating it in place would destroy the settings.
        let write_tmp = || -> std::io::Result<()> {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp_path)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()
        };
        if let Err(e) = write_tmp() {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(anyhow::Error::new(e)
                .context(format!("Failed to save config to {}", path.display())));
        }
        let mut rename_res = std::fs::rename(&tmp_path, path);
        for attempt in 1..=3u64 {
            if rename_res.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(40 * attempt));
            rename_res = std::fs::rename(&tmp_path, path);
        }
        if let Err(rename_err) = rename_res {
            tracing::warn!(
                "Atomic config rename failed ({rename_err}); falling back to direct write at {}",
                path.display()
            );
            let _ = std::fs::remove_file(&tmp_path);
            std::fs::write(path, &text)
                .with_context(|| format!("Failed to save config to {}", path.display()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_recognised_however_it_was_written_down() {
        for entry in [
            "1password",
            "1Password.exe",
            "  1PASSWORD.EXE  ",
            "\"1Password\"",
            r"C:\Program Files\1Password\app\8\1Password.exe",
            r#""C:\Program Files\1Password\app\8\1Password.exe" "#,
            "C:/Program Files/1Password/1password",
        ] {
            assert!(names_program(entry, "1Password.exe"), "{entry}");
        }
        for entry in ["", "  ", "\"\"", ".exe", "password", "1Password Helper.exe", r"C:\1Password\"] {
            assert!(!names_program(entry, "1Password.exe"), "{entry}");
        }
        assert!(names_program("M\u{FC}sli", "M\u{DC}SLI.exe"));
        assert!(!names_program("", ""));
    }

    #[test]
    fn a_sound_bitrate_is_one_the_encoder_can_do() {
        for (stored, real) in
            [(0, 96), (96, 96), (128, 128), (160, 160), (192, 192), (256, 192), (320, 192)]
        {
            let audio = AudioConfig { aac_bitrate_kbps: stored, ..Default::default() };
            assert_eq!(audio.track_kbps(), real, "{stored}");
        }
    }

    /// The way the recorder uses the two kinds of save: a change to one setting goes to
    /// memory first and then onto what is on disk, while a whole-settings save is made from
    /// memory. Run at the same moment, neither may undo the other. Without the lock the
    /// one-setting change could read the file, lose the processor to the whole save, and
    /// write its stale copy back over it.
    #[test]
    fn a_change_to_one_setting_and_a_whole_save_do_not_undo_each_other() {
        use std::sync::{Arc, Barrier, RwLock};
        let dir = std::env::temp_dir().join(format!("lumaclip_cfg_lock_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let clips = dir.join("clips");
        let memory = Arc::new(RwLock::new(AppConfig::default_with_clips_dir(clips.clone())));
        memory.read().unwrap().save(&path).unwrap();

        for round in 0..150u32 {
            let start = Arc::new(Barrier::new(2));
            let whole = {
                let (memory, path, start) = (Arc::clone(&memory), path.clone(), Arc::clone(&start));
                std::thread::spawn(move || {
                    start.wait();
                    let mut cfg = memory.write().unwrap();
                    cfg.upload.default_discord_limit_mb = 1_000 + round;
                    cfg.save(&path).unwrap();
                })
            };
            let one = {
                let (memory, path, start, clips) =
                    (Arc::clone(&memory), path.clone(), Arc::clone(&start), clips.clone());
                std::thread::spawn(move || {
                    start.wait();
                    let fps = Some(24 + round % 200);
                    memory.write().unwrap().export_choices.max_fps = fps;
                    AppConfig::update_on_disk(&path, clips, |cfg| {
                        cfg.export_choices.max_fps = fps;
                        true
                    })
                    .unwrap();
                })
            };
            whole.join().unwrap();
            one.join().unwrap();
            let on_disk: AppConfig =
                toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let in_memory = memory.read().unwrap();
            assert_eq!(
                (on_disk.upload.default_discord_limit_mb, on_disk.export_choices.max_fps),
                (1_000 + round, Some(24 + round % 200)),
                "round {round}: the file lost a change"
            );
            assert_eq!(on_disk.export_choices, in_memory.export_choices, "round {round}");
        }

        // An unchanged file is not rewritten; a missing one is created from the defaults.
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        let same = AppConfig::update_on_disk(&path, clips.clone(), |_| false).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), before);
        assert_eq!(same.upload.default_discord_limit_mb, 1_149);
        std::fs::remove_file(&path).unwrap();
        let created = AppConfig::update_on_disk(&path, clips.clone(), |_| false).unwrap();
        assert!(path.exists());
        assert_eq!(created.buffer.clips_dir, clips);
        // A damaged file is an error and is left alone.
        std::fs::write(&path, "video = 3").unwrap();
        assert!(AppConfig::update_on_disk(&path, clips, |_| true).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "video = 3");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_choices_are_remembered_without_touching_other_settings() {
        let dir = std::env::temp_dir().join(format!("lumaclip_cfg_choices_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let clips = dir.join("clips");

        // A settings file from before the choices existed starts with the defaults.
        let mut cfg = AppConfig::default_with_clips_dir(clips.clone());
        cfg.show_save_toast = false;
        cfg.upload.default_discord_limit_mb = 50;
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("[export_choices]"), "{text}");
        let start = text.find("[export_choices]").unwrap();
        let end = text[start + 1..].find("\n[").map_or(text.len(), |i| start + 1 + i);
        let old_text = format!("{}{}", &text[..start], &text[end..]);
        assert!(!old_text.contains("export_choices"));
        std::fs::write(&path, &old_text).unwrap();
        let loaded = AppConfig::load_or_create(&path, clips.clone()).unwrap();
        assert_eq!(loaded.export_choices, OutputOptions::default());

        // Remembering writes the choices and nothing else. A limit no export could mean is
        // not written.
        let chosen = OutputOptions {
            quality: ExportQuality::Best,
            codec: ExportCodec::Hevc,
            max_height: Some(1080),
            max_fps: Some(7),
        };
        let written = AppConfig::remember_export_choices(&path, clips.clone(), chosen).unwrap();
        assert_eq!(written, OutputOptions { max_fps: None, ..chosen });
        let reloaded = AppConfig::load_or_create(&path, clips.clone()).unwrap();
        assert_eq!(reloaded.export_choices, written);
        assert!(!reloaded.show_save_toast);
        assert_eq!(reloaded.upload.default_discord_limit_mb, 50);

        // A setting changed on disk in the meantime is kept.
        let mut other = reloaded.clone();
        other.start_with_windows = !other.start_with_windows;
        other.save(&path).unwrap();
        let back = OutputOptions { quality: ExportQuality::Smaller, ..written };
        AppConfig::remember_export_choices(&path, clips.clone(), back).unwrap();
        let last = AppConfig::load_or_create(&path, clips.clone()).unwrap();
        assert_eq!(last.export_choices, back);
        assert_eq!(last.start_with_windows, other.start_with_windows);

        // Choices that cannot be understood (a newer version's value, a hand edit) are
        // dropped on their own: the rest of the file is still read.
        let good = std::fs::read_to_string(&path).unwrap();
        assert!(good.contains("quality = \"smaller\""), "{good}");
        for (from, to) in [
            ("quality = \"smaller\"", "quality = \"ultra\""),
            ("codec = \"hevc\"", "codec = 7"),
            ("max_height = 1080", "max_height = -1"),
            ("[export_choices]", "export_choices = \"none\"\n[export_choices_old]"),
        ] {
            assert!(good.contains(from), "{from} in {good}");
            std::fs::write(&path, good.replace(from, to)).unwrap();
            let lenient = AppConfig::load_or_create(&path, clips.clone())
                .unwrap_or_else(|e| panic!("{to}: {e:#}"));
            assert_eq!(lenient.export_choices, OutputOptions::default(), "{to}");
            assert!(!lenient.show_save_toast, "{to}");
            assert_eq!(lenient.upload.default_discord_limit_mb, 50, "{to}");
        }
        // The settings sent by the Settings window (JSON) are read the same way.
        let mut as_json = serde_json::to_value(&last).unwrap();
        assert_eq!(serde_json::from_value::<AppConfig>(as_json.clone()).unwrap().export_choices, back);
        as_json["export_choices"]["quality"] = "ultra".into();
        assert_eq!(
            serde_json::from_value::<AppConfig>(as_json).unwrap().export_choices,
            OutputOptions::default()
        );
        // A file that is damaged elsewhere is still an error, and is left as it is.
        std::fs::write(&path, "video = 3").unwrap();
        assert!(AppConfig::remember_export_choices(&path, clips.clone(), chosen).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "video = 3");
        // No file yet: it is created with the defaults and the choices.
        std::fs::remove_file(&path).unwrap();
        AppConfig::remember_export_choices(&path, clips.clone(), chosen).unwrap();
        assert_eq!(AppConfig::load_or_create(&path, clips).unwrap().export_choices, written);

        assert_eq!(
            OutputOptions { max_height: Some(100), max_fps: Some(999), ..chosen }.sanitized(),
            OutputOptions { max_height: None, max_fps: None, ..chosen }
        );
        assert_eq!(
            OutputOptions { max_height: Some(1920), max_fps: Some(60), ..chosen }.sanitized(),
            OutputOptions { max_height: Some(1920), max_fps: Some(60), ..chosen }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_changed_path_setting_has_to_be_a_full_path() {
        let current = AppConfig::default_with_clips_dir(PathBuf::from(r"C:\Videos\LumaClip"));
        let with = |edit: &dyn Fn(&mut AppConfig)| {
            let mut cfg = current.clone();
            edit(&mut cfg);
            cfg.check_changed_paths(&current)
        };
        // Nothing changed, and full paths of every kind: accepted.
        assert!(with(&|_| {}).is_ok());
        assert!(with(&|c| c.buffer.clips_dir = PathBuf::from(r"D:\Clips")).is_ok());
        assert!(with(&|c| c.buffer.clips_dir = PathBuf::from(r"\\nas\share\Clips")).is_ok());
        assert!(with(&|c| c.buffer.ring_dir = Some(PathBuf::from(r"E:\Buffer"))).is_ok());
        assert!(with(&|c| c.ffmpeg_path = Some(PathBuf::from(r"C:\ffmpeg\bin\ffmpeg.exe"))).is_ok());
        assert!(with(&|c| c.buffer.ring_dir = None).is_ok());

        // Relative, drive-relative, rooted without a drive, and empty: refused, and the
        // message names the setting.
        for bad in ["Clips", r"..\Clips", "C:Clips", r"\Clips", "", "\"D:\\Clips\""] {
            let err = with(&|c| c.buffer.clips_dir = PathBuf::from(bad)).unwrap_err();
            assert!(format!("{err}").starts_with("The clips folder"), "{bad}: {err}");
        }
        let err = with(&|c| c.buffer.ring_dir = Some(PathBuf::from("buffer"))).unwrap_err();
        assert!(format!("{err}").starts_with("The replay folder"), "{err}");
        let err = with(&|c| c.ffmpeg_path = Some(PathBuf::from("ffmpeg.exe"))).unwrap_err();
        assert!(format!("{err}").starts_with("The FFmpeg location"), "{err}");

        // A value that is already in the settings file is not a reason to refuse other
        // changes.
        let mut old = current.clone();
        old.buffer.clips_dir = PathBuf::from("Clips");
        old.ffmpeg_path = Some(PathBuf::from("ffmpeg.exe"));
        let mut edited = old.clone();
        edited.replay_enabled = !edited.replay_enabled;
        assert!(edited.check_changed_paths(&old).is_ok());
    }

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("lumaclip_cfg_{tag}_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// Regression: an unplugged external/network clips drive made every config load fail,
    /// which stopped the app (and every Tauri command) from working at all.
    #[test]
    fn load_survives_an_unreachable_clips_folder() {
        let root = temp_root("noclips");
        let cfg_path = root.join("config.toml");
        // A folder underneath a regular file can never be created, like a missing drive.
        let blocker = root.join("not_a_dir");
        std::fs::write(&blocker, b"x").unwrap();
        let unreachable = blocker.join("Clips");
        AppConfig::default_with_clips_dir(unreachable.clone())
            .save(&cfg_path)
            .unwrap();

        let loaded = AppConfig::load_or_recover(&cfg_path, root.join("Default")).unwrap();
        assert_eq!(loaded.config.buffer.clips_dir, unreachable);
        assert!(!loaded.config_was_reset);
        assert_eq!(loaded.notes.len(), 1);
        assert!(loaded.notes[0].contains("not available"), "{}", loaded.notes[0]);
        // The convenience wrapper must succeed too (it is called by every Studio command).
        assert!(AppConfig::load_or_create(&cfg_path, root.join("Default")).is_ok());

        // First run with an unreachable default folder also starts.
        let fresh = root.join("fresh.toml");
        let first = AppConfig::load_or_recover(&fresh, unreachable).unwrap();
        assert!(fresh.exists());
        assert_eq!(first.notes.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn damaged_config_is_backed_up_and_reset_instead_of_blocking_startup() {
        let root = temp_root("corrupt");
        let cfg_path = root.join("config.toml");
        std::fs::write(&cfg_path, "replay_enabled = tru\n[video\nthis is not toml").unwrap();
        let clips = root.join("Clips");

        // The per-command loader must report the problem and leave the file alone: only the
        // startup path may replace it (a typo made while the app runs must not wipe settings).
        assert!(AppConfig::load_or_create(&cfg_path, clips.clone()).is_err());
        assert!(std::fs::read_to_string(&cfg_path).unwrap().contains("not toml"));

        let loaded = AppConfig::load_or_recover(&cfg_path, clips.clone()).unwrap();
        assert!(loaded.config_was_reset);
        assert_eq!(loaded.config.buffer.clips_dir, clips);
        assert!(loaded.notes.iter().any(|n| n.contains("reset to defaults")));

        let backups: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("config.toml.corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1, "the damaged file must be kept for the user");
        assert!(std::fs::read_to_string(backups[0].path()).unwrap().contains("not toml"));

        // The rewritten file is valid, so the next start is clean.
        let again = AppConfig::load_or_recover(&cfg_path, clips.clone()).unwrap();
        assert!(!again.config_was_reset);
        assert!(again.notes.is_empty());

        // A file that is not even valid UTF-8 is recovered the same way.
        std::fs::write(&cfg_path, [0xFFu8, 0xFE, 0x00, 0xC3, 0x28]).unwrap();
        let binary = AppConfig::load_or_recover(&cfg_path, clips).unwrap();
        assert!(binary.config_was_reset);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_settings_file_that_nobody_chose_has_no_storage_limit() {
        let root = temp_root("new");
        let (file, clips) = (root.join("config.toml"), root.join("Clips"));
        let limit = |cfg: AppConfig| cfg.buffer.max_unstarred_storage_gb;
        let on_disk = || limit(toml::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap());

        // No file: at the start, and when it goes away while LumaClip runs.
        let started = AppConfig::load_or_recover(&file, clips.clone()).unwrap();
        assert_eq!((started.is_new, limit(started.config), on_disk()), (true, 0, 0));
        std::fs::remove_file(&file).unwrap();
        assert_eq!((limit(AppConfig::load_or_create(&file, clips.clone()).unwrap()), on_disk()), (0, 0));
        std::fs::remove_file(&file).unwrap();
        AppConfig::update_on_disk(&file, clips.clone(), |cfg| {
            cfg.onboarding_completed = true;
            true
        })
        .unwrap();
        assert_eq!(on_disk(), 0);

        // The limit that somebody chose stays, until the file is damaged.
        AppConfig::update_on_disk(&file, clips.clone(), |cfg| {
            cfg.buffer.max_unstarred_storage_gb = 200;
            true
        })
        .unwrap();
        let chosen = AppConfig::load_or_recover(&file, clips.clone()).unwrap();
        assert_eq!((chosen.is_new, limit(chosen.config)), (false, 200));
        let good = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, good.replace("fps = 60", "fps = 6o")).unwrap();
        let reset = AppConfig::load_or_recover(&file, clips).unwrap();
        assert_eq!((reset.is_new, limit(reset.config), on_disk()), (true, 0, 0));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolution_preserves_ultrawide_and_never_upscales() {
        // 4K 16:9 -> 1440p
        assert_eq!(ResolutionPreset::P1440.resolve_dimensions(3840, 2160), (2560, 1440));
        // 4K 16:9 -> 1080p
        assert_eq!(ResolutionPreset::P1080.resolve_dimensions(3840, 2160), (1920, 1080));
        // 3440x1440 ultrawide -> 1080p keeps 21:9 aspect (~2580x1080)
        assert_eq!(ResolutionPreset::P1080.resolve_dimensions(3440, 1440), (2580, 1080));
        // 1080p source asked for 4K does NOT upscale
        assert_eq!(ResolutionPreset::P2160.resolve_dimensions(1920, 1080), (1920, 1080));
    }

    #[test]
    fn encode_params_match_rtx40_av1_calibrated_tiers() {
        let cfg = VideoConfig::default();
        assert!(!cfg.allow_desktop_recording);
        assert!(cfg.ignored_game_executables.is_empty());
        assert_eq!(cfg.quality_tier, QualityTier::Balanced);
        assert_eq!(cfg.custom_cq, 26);
        assert_eq!(cfg.custom_max_bitrate_mbps, 32);

        let p4k = cfg.resolve_encode_params(3840, 2160);
        assert_eq!(p4k.cq, 26);
        assert_eq!(p4k.max_bitrate_kbps, 32_000);
        assert_eq!(p4k.avg_bitrate_kbps, 20_800);
        // The default mode: one engine is enough for 4K at 60 FPS, and nothing on CUDA.
        assert_eq!(p4k.encoder_mode, EncoderMode::Performance);
        assert!(!p4k.split_frame_encoding);
        assert!(!p4k.temporal_aq);

        let p1440 = cfg.resolve_encode_params(2560, 1440);
        assert_eq!(p1440.cq, 26);
        assert_eq!(p1440.max_bitrate_kbps, 20_000);

        let p1080 = cfg.resolve_encode_params(1920, 1080);
        assert_eq!(p1080.cq, 26);
        assert_eq!(p1080.max_bitrate_kbps, 12_000);
        assert!(!p1080.split_frame_encoding);

        let mut cfg_120 = cfg.clone();
        cfg_120.fps = 120;
        assert_eq!(cfg_120.resolve_encode_params(3840, 2160).max_bitrate_kbps, 48_000);
        assert_eq!(cfg_120.resolve_encode_params(2560, 1440).max_bitrate_kbps, 30_000);
        assert_eq!(cfg_120.resolve_encode_params(1920, 1080).max_bitrate_kbps, 18_000);

        let mut compact = cfg.clone();
        compact.quality_tier = QualityTier::Compact;
        assert_eq!(compact.resolve_encode_params(3840, 2160).cq, 30);
        assert_eq!(compact.resolve_encode_params(3840, 2160).max_bitrate_kbps, 22_000);
        assert_eq!(compact.resolve_encode_params(2560, 1440).max_bitrate_kbps, 14_000);
        assert_eq!(compact.resolve_encode_params(1920, 1080).max_bitrate_kbps, 8_000);
        compact.fps = 120;
        assert_eq!(compact.resolve_encode_params(3840, 2160).max_bitrate_kbps, 33_000);
        assert_eq!(compact.resolve_encode_params(2560, 1440).max_bitrate_kbps, 21_000);
        assert_eq!(compact.resolve_encode_params(1920, 1080).max_bitrate_kbps, 12_000);

        let mut archival = cfg.clone();
        archival.quality_tier = QualityTier::Archival;
        assert_eq!(archival.resolve_encode_params(3840, 2160).cq, 20);
        assert_eq!(archival.resolve_encode_params(3840, 2160).max_bitrate_kbps, 55_000);
        assert_eq!(archival.resolve_encode_params(2560, 1440).max_bitrate_kbps, 35_000);
        assert_eq!(archival.resolve_encode_params(1920, 1080).max_bitrate_kbps, 22_000);

        archival.fps = 120;
        assert_eq!(archival.resolve_encode_params(3840, 2160).max_bitrate_kbps, 82_000);
        assert_eq!(archival.resolve_encode_params(2560, 1440).max_bitrate_kbps, 52_000);
        assert_eq!(archival.resolve_encode_params(1920, 1080).max_bitrate_kbps, 33_000);

        let mut maximum = cfg.clone();
        maximum.quality_tier = QualityTier::Maximum;
        assert_eq!(maximum.resolve_encode_params(3840, 2160).cq, 18);
        assert_eq!(maximum.resolve_encode_params(3840, 2160).max_bitrate_kbps, 100_000);
        assert_eq!(maximum.resolve_encode_params(2560, 1440).max_bitrate_kbps, 70_000);
        assert_eq!(maximum.resolve_encode_params(1920, 1080).max_bitrate_kbps, 45_000);
        maximum.fps = 120;
        assert_eq!(maximum.resolve_encode_params(3840, 2160).max_bitrate_kbps, 140_000);
        assert_eq!(maximum.resolve_encode_params(2560, 1440).max_bitrate_kbps, 100_000);
        assert_eq!(maximum.resolve_encode_params(1920, 1080).max_bitrate_kbps, 65_000);
        maximum.codec = VideoCodec::Hevc10Bit;
        assert_eq!(maximum.resolve_encode_params(3840, 2160).max_bitrate_kbps, 182_000);

        // Each step is above the one before it, at every size and frame rate.
        for fps in [60, 120] {
            for out_h in [1080, 1440, 2160] {
                let caps: Vec<u32> = [
                    QualityTier::Compact,
                    QualityTier::Balanced,
                    QualityTier::Archival,
                    QualityTier::Maximum,
                ]
                .into_iter()
                .map(|quality_tier| {
                    let v = VideoConfig { fps, quality_tier, ..cfg.clone() };
                    v.resolve_encode_params(out_h * 16 / 9, out_h).max_bitrate_kbps
                })
                .collect();
                assert!(caps.windows(2).all(|w| w[0] < w[1]), "{out_h}p{fps}: {caps:?}");
            }
        }

        // The table the interface shows its numbers from is checked against the same file
        // (apps/lumaclip-studio/tests/types.test.mjs): a change here that is not made
        // there fails one of the two.
        #[derive(Deserialize)]
        struct Row {
            tier: QualityTier,
            codec: VideoCodec,
            height: u32,
            fps: u32,
            custom_cq: Option<u8>,
            custom_max_bitrate_mbps: Option<u32>,
            cq: u8,
            max_mbps: u32,
        }
        let rows: Vec<Row> =
            serde_json::from_str(include_str!("../tests/data/recording-bitrates.json")).unwrap();
        for r in &rows {
            let v = VideoConfig {
                fps: r.fps,
                codec: r.codec,
                quality_tier: r.tier,
                custom_cq: r.custom_cq.unwrap_or(cfg.custom_cq),
                custom_max_bitrate_mbps: r
                    .custom_max_bitrate_mbps
                    .unwrap_or(cfg.custom_max_bitrate_mbps),
                ..cfg.clone()
            };
            let got = v.resolve_encode_params(r.height * 16 / 9, r.height);
            let what = format!("{:?} {:?} {}p{}", r.tier, r.codec, r.height, r.fps);
            assert_eq!(got.cq, r.cq, "{what}: quality target");
            assert_eq!(got.max_bitrate_kbps, r.max_mbps * 1000, "{what}: bitrate limit");
        }
        // Every step is in the file at every size, frame rate and codec.
        for tier in [
            QualityTier::Compact,
            QualityTier::Balanced,
            QualityTier::Archival,
            QualityTier::Maximum,
        ] {
            for codec in [VideoCodec::Av110Bit, VideoCodec::Hevc10Bit] {
                for height in [1080, 1440, 2160] {
                    for fps in [60, 120] {
                        assert!(
                            rows.iter().any(|r| r.tier == tier
                                && r.codec == codec
                                && r.height == height
                                && r.fps == fps),
                            "{tier:?} {codec:?} {height}p{fps} is missing from the table file"
                        );
                    }
                }
            }
        }

        // A name this version does not know (a step a later version added) is read as
        // Balanced, and the rest of the settings survive.
        #[derive(Deserialize)]
        struct Lenient {
            #[serde(deserialize_with = "quality_tier_or_balanced")]
            quality_tier: QualityTier,
            fps: u32,
        }
        let later: Lenient = toml::from_str("quality_tier = \"ultra\"\nfps = 120").unwrap();
        assert_eq!((later.quality_tier, later.fps), (QualityTier::Balanced, 120));
        let number: Lenient = toml::from_str("quality_tier = 7\nfps = 60").unwrap();
        assert_eq!(number.quality_tier, QualityTier::Balanced);
        for (name, tier) in [
            ("compact", QualityTier::Compact),
            ("balanced", QualityTier::Balanced),
            ("sweet_spot", QualityTier::Balanced),
            ("archival", QualityTier::Archival),
            ("maximum", QualityTier::Maximum),
            ("custom", QualityTier::Custom),
        ] {
            let known: Lenient =
                toml::from_str(&format!("quality_tier = \"{name}\"\nfps = 60")).unwrap();
            assert_eq!(known.quality_tier, tier, "{name}");
            let json: Lenient =
                serde_json::from_str(&format!("{{\"quality_tier\":\"{name}\",\"fps\":60}}")).unwrap();
            assert_eq!(json.quality_tier, tier, "{name} from the interface");
        }

        // The settings file names the tiers in lower case; the new one included.
        #[derive(Serialize, Deserialize)]
        struct Wrap {
            quality_tier: QualityTier,
        }
        let text = toml::to_string(&Wrap { quality_tier: QualityTier::Maximum }).unwrap();
        assert_eq!(text.trim(), "quality_tier = \"maximum\"");
        let back: Wrap = toml::from_str(&text).unwrap();
        assert_eq!(back.quality_tier, QualityTier::Maximum);

        let mut hevc_balanced = cfg.clone();
        hevc_balanced.codec = VideoCodec::Hevc10Bit;
        assert_eq!(hevc_balanced.resolve_encode_params(1920, 1080).max_bitrate_kbps, 16_000);
        assert_eq!(hevc_balanced.resolve_encode_params(2560, 1440).max_bitrate_kbps, 26_000);
        assert_eq!(hevc_balanced.resolve_encode_params(3840, 2160).max_bitrate_kbps, 42_000);
    }

    #[test]
    fn onboarding_completed_defaults_false_and_preserves_legacy_toml() {
        let def = AppConfig::default();
        assert!(!def.onboarding_completed);
        assert!(!def.start_with_windows);

        let full_toml = toml::to_string_pretty(&def).unwrap();
        let legacy_toml: String = full_toml
            .lines()
            .filter(|line| {
                let t = line.trim_start();
                !t.starts_with("onboarding_completed")
                    && !t.starts_with("ignored_game_executables")
            })
            .collect::<Vec<_>>()
            .join("\n")
            .replace("quality_tier = \"balanced\"", "quality_tier = \"sweet_spot\"");

        let parsed: AppConfig = toml::from_str(&legacy_toml).unwrap();
        assert!(!parsed.onboarding_completed);
        assert_eq!(parsed.video.codec, VideoCodec::Av110Bit);
        assert_eq!(parsed.video.quality_tier, QualityTier::Balanced);
        assert!(parsed.video.ignored_game_executables.is_empty());
        assert_eq!(parsed.video.resolve_encode_params(3840, 2160).avg_bitrate_kbps, 20_800);
    }

    #[test]
    fn allow_desktop_recording_defaults_false_on_legacy_toml() {
        let def = AppConfig::default();
        assert!(!def.video.allow_desktop_recording);

        let full_toml = toml::to_string_pretty(&def).unwrap();
        let legacy_toml: String = full_toml
            .lines()
            .filter(|line| !line.trim_start().starts_with("allow_desktop_recording"))
            .collect::<Vec<_>>()
            .join("\n");

        let parsed: AppConfig = toml::from_str(&legacy_toml).unwrap();
        assert!(!parsed.video.allow_desktop_recording);

        let mut enabled = def.clone();
        enabled.video.allow_desktop_recording = true;
        let enabled_toml = toml::to_string_pretty(&enabled).unwrap();
        let reparsed: AppConfig = toml::from_str(&enabled_toml).unwrap();
        assert!(reparsed.video.allow_desktop_recording);
    }

    #[test]
    fn save_creates_and_overwrites_existing_config_cleanly() {
        let dir = std::env::temp_dir().join(format!("lumaclip_cfg_save_{}", uuid::Uuid::new_v4()));
        let cfg_path = dir.join("config.toml");

        let mut cfg = AppConfig::default_with_clips_dir(dir.join("Clips"));
        cfg.save(&cfg_path).unwrap();
        assert!(cfg_path.is_file());

        cfg.onboarding_completed = true;
        cfg.video.fps = 120;
        cfg.save(&cfg_path).unwrap();

        let reloaded = AppConfig::load_or_create(&cfg_path, dir.join("Clips")).unwrap();
        assert!(reloaded.onboarding_completed);
        assert_eq!(reloaded.video.fps, 120);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replay_enabled_defaults_true_and_toggle_replay_roundtrips() {
        let def = AppConfig::default();
        assert!(def.replay_enabled);
        assert_eq!(def.hotkeys.toggle_replay, None);

        let full_toml = toml::to_string_pretty(&def).unwrap();
        let legacy_toml: String = full_toml
            .lines()
            .filter(|line| {
                let t = line.trim_start();
                !t.starts_with("replay_enabled") && !t.starts_with("toggle_replay")
            })
            .collect::<Vec<_>>()
            .join("\n");

        let legacy_parsed: AppConfig = toml::from_str(&legacy_toml).unwrap();
        assert!(legacy_parsed.replay_enabled);
        assert_eq!(legacy_parsed.hotkeys.toggle_replay, None);

        // Screenshots: a new install gets a key, a settings file from before them does not
        // (an update must not take a key the user never chose), and both get the defaults
        // for how a screenshot is saved.
        assert_eq!(def.hotkeys.take_screenshot.as_deref(), Some("Alt+F1"));
        assert_eq!(def.screenshots, ScreenshotConfig::default());
        assert!(def.screenshots.keep_hdr_original);
        assert!(full_toml.contains("take_screenshot") && full_toml.contains("[screenshots]"));
        let mut in_screenshots = false;
        let before_screenshots: String = full_toml
            .lines()
            .filter(|line| {
                let t = line.trim();
                if t.starts_with('[') {
                    in_screenshots = t == "[screenshots]";
                }
                !in_screenshots && !t.starts_with("take_screenshot")
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!before_screenshots.contains("screenshot"));
        let old: AppConfig = toml::from_str(&before_screenshots).unwrap();
        assert_eq!(old.hotkeys.take_screenshot, None);
        assert_eq!(old.screenshots, ScreenshotConfig::default());
        assert_eq!(old.hotkeys.save_replay, "Alt+F10");

        let mut custom = AppConfig::default();
        custom.replay_enabled = false;
        custom.hotkeys.toggle_replay = Some("Alt+F7".into());
        let custom_toml = toml::to_string_pretty(&custom).unwrap();
        let custom_parsed: AppConfig = toml::from_str(&custom_toml).unwrap();
        assert!(!custom_parsed.replay_enabled);
        assert_eq!(custom_parsed.hotkeys.toggle_replay.as_deref(), Some("Alt+F7"));
    }

    #[test]
    fn replay_duration_bounds_and_ring_footprint_estimate_match_ring_formula() {
        assert_eq!(MIN_REPLAY_DURATION_SECS, 15);
        assert_eq!(MAX_REPLAY_DURATION_SECS, 1200);

        let est_20m_4k = BufferConfig::estimate_ring_bytes(1200, 65_000);
        let expected = ((1200u64 * ((65_000u64 + 1024) * 1000 / 8)) * 135) / 100;
        assert_eq!(est_20m_4k, expected);
        assert_eq!(est_20m_4k, 13_369_860_000);

        // Values above MAX_REPLAY_DURATION_SECS clamp to 1200s
        assert_eq!(BufferConfig::estimate_ring_bytes(9999, 65_000), est_20m_4k);

        // Very small durations clamp to MIN_REPLAY_DURATION_SECS and respect the 64 MiB floor
        assert_eq!(BufferConfig::estimate_ring_bytes(1, 500), 64 * 1024 * 1024);
        assert_eq!(
            BufferConfig::estimate_ring_bytes(1, 65_000),
            BufferConfig::estimate_ring_bytes(MIN_REPLAY_DURATION_SECS, 65_000)
        );
    }

    #[test]
    fn legacy_config_with_removed_youtube_client_id_still_loads() {
        let def = AppConfig::default();
        let toml_text = toml::to_string_pretty(&def).unwrap();
        let with_legacy = toml_text.replace(
            "default_discord_limit_mb = 20",
            "youtube_client_id = \"legacy-oauth-client\"\ndefault_discord_limit_mb = 10",
        );
        assert!(with_legacy.contains("youtube_client_id"));
        let parsed: AppConfig = toml::from_str(&with_legacy).unwrap();
        // 20 MB is for new installs: what a settings file names is what the user has.
        assert_eq!(def.upload.default_discord_limit_mb, 20);
        assert_eq!(parsed.upload.default_discord_limit_mb, 10);
    }

    #[test]
    fn settings_from_before_the_sounds_and_the_second_key_get_their_defaults() {
        let text = toml::to_string_pretty(&AppConfig::default()).unwrap();
        let mut table: toml::Table = toml::from_str(&text).unwrap();
        table.remove("sounds").expect("the sounds have a table of their own");
        let video = table.get_mut("video").unwrap().as_table_mut().unwrap();
        assert!(video.remove("monitor_id").is_none(), "no monitor chosen: nothing is written");
        let old: AppConfig = toml::from_str(&toml::to_string(&table).unwrap()).unwrap();
        assert_eq!(old.sounds, SoundConfig { enabled: true, volume: 60 });
        assert_eq!(old.hotkeys.save_last_30, None);
        assert_eq!(old.video.monitor_id, None);
    }
}

#[cfg(test)]
mod encoder_mode_tests {
    use super::*;

    fn video(encoder_mode: EncoderMode, fps: u32) -> VideoConfig {
        VideoConfig { encoder_mode, fps, ..VideoConfig::default() }
    }

    #[test]
    fn the_mode_changes_the_encoders_work_and_never_the_bitrate() {
        for fps in [60u32, 120] {
            for height in [1080u32, 1440, 2160] {
                let width = height * 16 / 9;
                let fast =
                    video(EncoderMode::Performance, fps).resolve_encode_params(width, height);
                let sharp = video(EncoderMode::Quality, fps).resolve_encode_params(width, height);
                assert_eq!(fast.encoder_mode, EncoderMode::Performance);
                assert_eq!(sharp.encoder_mode, EncoderMode::Quality);
                assert_eq!(
                    (fast.cq, fast.max_bitrate_kbps, fast.avg_bitrate_kbps),
                    (sharp.cq, sharp.max_bitrate_kbps, sharp.avg_bitrate_kbps),
                    "{height}p{fps}"
                );
            }
        }
    }

    #[test]
    fn quality_splits_frames_as_before_and_performance_only_where_one_engine_is_short() {
        // (width, lines, fps, Performance, Quality)
        for (width, height, fps, fast, sharp) in [
            (1920u32, 1080u32, 60u32, false, false),
            (1920, 1080, 120, false, false),
            (1920, 1080, 240, false, false),
            (2560, 1440, 60, false, true),
            (2560, 1440, 120, false, true),
            (2560, 1440, 144, false, true),
            (2560, 1440, 165, true, true),
            (2560, 1440, 240, true, true),
            (3840, 2160, 30, false, true),
            (3840, 2160, 60, false, true),
            (3840, 2160, 72, false, true),
            (3840, 2160, 75, true, true),
            (3840, 2160, 120, true, true),
            // Ultrawide: the pixels count, not the lines. 21:9 at 1440 lines and 120 FPS
            // is just under the limit; 32:9 has twice the pixels of 16:9.
            (3440, 1440, 60, false, true),
            (3440, 1440, 120, false, true),
            (3840, 1600, 120, true, true),
            (5120, 1440, 60, false, true),
            (5120, 1440, 120, true, true),
            (7680, 2160, 60, true, true),
            // A tall picture has fewer pixels than its lines suggest.
            (1440, 2560, 60, false, true),
            // Never below 1440 lines, however wide or fast.
            (2560, 1080, 120, false, false),
            (3840, 1080, 240, false, false),
        ] {
            assert_eq!(
                video(EncoderMode::Performance, fps)
                    .resolve_encode_params(width, height)
                    .split_frame_encoding,
                fast,
                "Performance {width}x{height}@{fps}"
            );
            assert_eq!(
                video(EncoderMode::Quality, fps)
                    .resolve_encode_params(width, height)
                    .split_frame_encoding,
                sharp,
                "Quality {width}x{height}@{fps}"
            );
        }
        // The switch still turns it off everywhere.
        for mode in [EncoderMode::Performance, EncoderMode::Quality] {
            let off = VideoConfig { dual_nvenc_split_frame: false, ..video(mode, 120) };
            assert!(!off.resolve_encode_params(3840, 2160).split_frame_encoding, "{mode:?}");
        }
    }

    #[test]
    fn temporal_aq_needs_quality_mode_and_the_users_switch() {
        for (mode, zero_cuda_contention, expected) in [
            (EncoderMode::Performance, true, false),
            // The old switch alone must not bring CUDA work back in Performance.
            (EncoderMode::Performance, false, false),
            (EncoderMode::Quality, true, false),
            (EncoderMode::Quality, false, true),
        ] {
            let cfg = VideoConfig { zero_cuda_contention, ..video(mode, 60) };
            assert_eq!(
                cfg.resolve_encode_params(2560, 1440).temporal_aq,
                expected,
                "{mode:?}, zero_cuda_contention = {zero_cuda_contention}"
            );
        }
    }

    /// The names of the capture modes are what an older LumaClip can read. One that it does not
    /// know would make it take the whole file for damaged.
    #[test]
    fn settings_from_before_the_choice_get_the_capture_that_costs_least() {
        let chosen = VideoConfig { always_the_window: true, ..VideoConfig::default() };
        let written = toml::to_string(&chosen).unwrap();
        assert!(written.contains("capture_mode = \"wgc_game_window\""), "{written}");
        let read: VideoConfig = toml::from_str(&written).unwrap();
        assert!(read.always_the_window);

        let old: Vec<_> = written.lines().filter(|l| !l.starts_with("always_the_window")).collect();
        let read: VideoConfig = toml::from_str(&old.join("\n")).unwrap();
        assert!(!read.always_the_window);
        assert_eq!(read.capture_mode, CaptureMode::WgcGameWindow);
    }

    #[test]
    fn settings_from_before_the_mode_get_performance_and_unknown_names_do_no_harm() {
        let written = toml::to_string(&VideoConfig::default()).unwrap();
        assert!(written.contains("encoder_mode = \"performance\""), "{written}");

        // 1.1.0 and older wrote no such line.
        let old: String = written
            .lines()
            .filter(|line| !line.starts_with("encoder_mode"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!old.contains("encoder_mode"));
        let read: VideoConfig = toml::from_str(&old).unwrap();
        assert_eq!(read.encoder_mode, EncoderMode::Performance);
        assert_eq!(read.fps, 60);

        let quality = written.replace("encoder_mode = \"performance\"", "encoder_mode = \"quality\"");
        let read: VideoConfig = toml::from_str(&quality).unwrap();
        assert_eq!(read.encoder_mode, EncoderMode::Quality);

        // A name from a later version, or a hand edit: the default, and the rest is kept.
        for odd in ["encoder_mode = \"turbo\"", "encoder_mode = 3"] {
            let text = written
                .replace("encoder_mode = \"performance\"", odd)
                .replace("fps = 60", "fps = 120");
            let read: VideoConfig = toml::from_str(&text).unwrap();
            assert_eq!(read.encoder_mode, EncoderMode::Performance, "{odd}");
            assert_eq!(read.fps, 120, "{odd}");
        }

        // The interface sends the same names as JSON.
        let json = serde_json::to_string(&video(EncoderMode::Quality, 60)).unwrap();
        assert!(json.contains("\"encoder_mode\":\"quality\""), "{json}");
        let back: VideoConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.encoder_mode, EncoderMode::Quality);
    }
}
