use crate::mf_aac::{ComInitGuard, MfAacEncoder};
use crate::process_tree::{find_root_pid_for_executable, resolve_root_pid};
use crate::resampler::{AudioResampler, ChannelFormat};
use anyhow::{anyhow, Context, Result};
use crossbeam_channel::{Sender, TrySendError};
use lumaclip_capture::qpc_now_us;
use lumaclip_core::AudioConfig;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::{implement, Interface, IUnknown, GUID, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IMMDeviceCollection, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    DEVICE_STATE_ACTIVE, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, IAgileObject, IAgileObject_Impl, CLSCTX_ALL, STGM_READ,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;

const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_DATA1: u32 = 0x00000003;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const WAVE_FORMAT_PCM_TAG: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 3;
const SPEAKER_FRONT_LEFT_RIGHT: u32 = 0x0000_0003; // SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT
const AAC_SAMPLES_PER_FRAME: u64 = 1024;
const AUDIO_SAMPLE_RATE_HZ: u64 = 48_000;
/// 1024 samples @ 48 kHz = 21,333.33... us
const ONE_AAC_FRAME_US: i64 = 21_334;
/// Active-stream silence threshold (2 AAC frames) so normal 10-20ms WASAPI jitter doesn't over-pad.
const ACTIVE_SILENCE_THRESHOLD_US: i64 = 42_667;
const MAX_LOOP_SLEEP_MS: u64 = 10;

#[derive(Debug, Clone)]
pub struct EncodedAudioPacket {
    pub track_index: u8,
    pub track_name: Arc<str>,
    pub data: Vec<u8>,
    pub pts_us: i64,
    pub duration_us: i64,
    pub rms_db: f32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Debug, Clone)]
pub enum AudioTrackTarget {
    /// Dynamic sticky Game PID via WASAPI Process Loopback (falls back to system loopback if pid==0).
    GameProcess(Arc<AtomicU32>),
    /// Voice chat executables (root PID tree resolved automatically, e.g. Discord.exe).
    VoiceApps(Vec<String>),
    /// Microphone WASAPI capture device.
    Microphone(Option<String>),
    /// Other desktop audio excluding active Game PID (or excluding Voice/LumaClip in DXGI mode).
    OtherDesktop(Arc<AtomicU32>),
}

/// Enumerates active Windows WASAPI audio capture endpoints (`eCapture`, `DEVICE_STATE_ACTIVE`)
/// and marks the default `eConsole` endpoint.
pub fn list_input_devices() -> Result<Vec<AudioDeviceInfo>> {
    let _com = ComInitGuard::init_multithreaded();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("Failed to create MMDeviceEnumerator")?;

        let default_id = enumerator
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .ok()
            .and_then(|dev| dev.GetId().ok())
            .map(|p| pwstr_to_string_and_free(p))
            .filter(|s| !s.is_empty());

        let collection: IMMDeviceCollection = enumerator
            .EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)
            .context("EnumAudioEndpoints(eCapture) failed")?;
        let count = collection.GetCount()?;
        let mut devices = Vec::with_capacity(count as usize);

        for i in 0..count {
            let Ok(dev) = collection.Item(i) else {
                continue;
            };
            let Ok(id_pwstr) = dev.GetId() else {
                continue;
            };
            let id = pwstr_to_string_and_free(id_pwstr);
            if id.is_empty() {
                continue;
            }
            let name = dev
                .OpenPropertyStore(STGM_READ)
                .ok()
                .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName).ok())
                .map(|pv| pv.to_string())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| id.clone());
            let is_default = default_id.as_deref() == Some(id.as_str());
            devices.push(AudioDeviceInfo {
                id,
                name,
                is_default,
            });
        }

        devices.sort_by(|a, b| {
            b.is_default
                .cmp(&a.is_default)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(devices)
    }
}

unsafe fn pwstr_to_string_and_free(p: PWSTR) -> String {
    if p.0.is_null() {
        return String::new();
    }
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

/// Owned Win32 event handle closed only when all `Arc<OwnedEvent>` references drop,
/// preventing use-after-close if `activate_process_loopback` times out before `ActivateCompleted` fires.
struct OwnedEvent(HANDLE);
unsafe impl Send for OwnedEvent {}
unsafe impl Sync for OwnedEvent {}

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct ActivationCompletion {
    event: Arc<OwnedEvent>,
    result: Mutex<Option<Result<IAudioClient>>>,
}

impl IAgileObject_Impl for ActivationCompletion_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationCompletion_Impl {
    fn ActivateCompleted(
        &self,
        op: Option<&IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let res = (|| -> Result<IAudioClient> {
            let op = op.ok_or_else(|| anyhow!("Null activation op"))?;
            let mut hr = windows::core::HRESULT(0);
            let mut iface: Option<IUnknown> = None;
            unsafe {
                op.GetActivateResult(&mut hr, &mut iface)?;
            }
            hr.ok()?;
            let client: IAudioClient = iface
                .context("ActivateAudioInterfaceAsync returned null interface")?
                .cast()?;
            Ok(client)
        })();
        *self.result.lock() = Some(res);
        unsafe {
            let _ = SetEvent(self.event.0);
        }
        Ok(())
    }
}

/// Activates a Windows 11 WASAPI Process Loopback `IAudioClient` targeting `pid`'s entire process tree.
fn activate_process_loopback(pid: u32, include_tree: bool) -> Result<IAudioClient> {
    unsafe {
        let event = Arc::new(OwnedEvent(CreateEventW(None, false, false, None)?));
        let handler_impl = ActivationCompletion {
            event: Arc::clone(&event),
            result: Mutex::new(None),
        };
        let handler: IActivateAudioInterfaceCompletionHandler = handler_impl.into();

        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: if include_tree {
                        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                    } else {
                        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                    },
                },
            },
        };

        #[repr(C)]
        struct RawBlobPropVariant {
            vt: u16,
            w_reserved1: u16,
            w_reserved2: u16,
            w_reserved3: u16,
            cb_size: u32,
            _pad: u32,
            p_blob_data: *mut u8,
        }

        let prop = RawBlobPropVariant {
            vt: VT_BLOB.0,
            w_reserved1: 0,
            w_reserved2: 0,
            w_reserved3: 0,
            cb_size: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            _pad: 0,
            p_blob_data: &mut params as *mut _ as *mut u8,
        };

        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&prop as *const RawBlobPropVariant as *const windows_core::PROPVARIANT),
            &handler,
        )
        .context("ActivateAudioInterfaceAsync(PROCESS_LOOPBACK) failed")?;
        let _ = op;

        let wait = WaitForSingleObject(event.0, 3000);
        if wait != WAIT_OBJECT_0 {
            return Err(anyhow!(
                "Timed out activating WASAPI process loopback for PID {pid}"
            ));
        }

        // Retrieve activation result
        let concrete: &ActivationCompletion = windows::core::AsImpl::as_impl(&handler);
        let out = concrete
            .result
            .lock()
            .take()
            .unwrap_or_else(|| Err(anyhow!("Activation completed without result")));
        out
    }
}

fn open_default_endpoint(capture_mic: bool, device_id: Option<&str>) -> Result<IAudioClient> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = match device_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => {
                let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
                enumerator.GetDevice(PCWSTR(wide.as_ptr())).or_else(|_| {
                    enumerator.GetDefaultAudioEndpoint(
                        if capture_mic { eCapture } else { eRender },
                        eConsole,
                    )
                })?
            }
            None => enumerator.GetDefaultAudioEndpoint(
                if capture_mic { eCapture } else { eRender },
                eConsole,
            )?,
        };
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        Ok(client)
    }
}

/// Manages all configured WASAPI capture tracks (Game, Voice/Discord, Microphone, Other).
pub struct AudioCaptureManager {
    stop_flag: Arc<AtomicBool>,
    active_game_pid: Arc<AtomicU32>,
    track_peaks: Vec<Arc<AtomicU32>>,
    handles: Vec<JoinHandle<()>>,
    track_names: Vec<String>,
}

impl AudioCaptureManager {
    pub fn start(cfg: &AudioConfig, tx: Sender<EncodedAudioPacket>) -> Result<Self> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let active_game_pid = Arc::new(AtomicU32::new(0));
        let mut track_peaks = Vec::new();
        let mut handles = Vec::new();
        let mut track_names = Vec::new();
        let voice_exes = cfg.voice_app_executables.clone();

        let mut spawn_track = |name: &str, target: AudioTrackTarget| {
            let idx = track_names.len() as u8;
            track_names.push(name.to_string());
            let stop = stop_flag.clone();
            let tx_c = tx.clone();
            let track_name: Arc<str> = Arc::from(name);
            let bitrate = cfg.aac_bitrate_kbps;
            let voice_exes_c = voice_exes.clone();
            let peak_atom = Arc::new(AtomicU32::new((-96.0_f32).to_bits()));
            track_peaks.push(peak_atom.clone());

            let handle = thread::Builder::new()
                .name(format!("lumaclip-audio-{idx}-{name}"))
                .spawn(move || {
                    run_track_loop(
                        idx,
                        track_name,
                        target,
                        voice_exes_c,
                        bitrate,
                        stop,
                        peak_atom,
                        tx_c,
                    );
                })
                .expect("failed to spawn audio capture thread");
            handles.push(handle);
        };

        if cfg.capture_game_track {
            spawn_track("Game", AudioTrackTarget::GameProcess(active_game_pid.clone()));
        }
        if cfg.capture_voice_track {
            spawn_track(
                "Voice",
                AudioTrackTarget::VoiceApps(cfg.voice_app_executables.clone()),
            );
        }
        if cfg.capture_mic_track {
            spawn_track(
                "Microphone",
                AudioTrackTarget::Microphone(cfg.mic_device_id.clone()),
            );
        }
        if cfg.capture_other_desktop_track {
            spawn_track(
                "Other",
                AudioTrackTarget::OtherDesktop(active_game_pid.clone()),
            );
        }

        Ok(Self {
            stop_flag,
            active_game_pid,
            track_peaks,
            handles,
            track_names,
        })
    }

    /// Updates the sticky Game PID (automatically resolves root parent PID for tree loopback).
    pub fn set_active_game_pid(&self, pid: u32) {
        let root = if pid > 0 { resolve_root_pid(pid) } else { 0 };
        self.active_game_pid.store(root, Ordering::Relaxed);
    }

    pub fn track_names(&self) -> &[String] {
        &self.track_names
    }

    /// Returns the smoothed live peak audio level in dBFS (`-96.0..=0.0`) across all active tracks.
    pub fn active_peak_db(&self) -> f32 {
        self.track_peaks
            .iter()
            .map(|p| f32::from_bits(p.load(Ordering::Relaxed)))
            .fold(-96.0_f32, f32::max)
    }
}

impl Drop for AudioCaptureManager {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

/// Rational sample-grid clock anchored to `qpc_now_us()` at stream start.
struct AudioTimelineClock {
    stream_start_us: i64,
    fed_samples_48k: u64,
    emitted_frames: u64,
}

impl AudioTimelineClock {
    fn new(stream_start_us: i64) -> Self {
        Self {
            stream_start_us,
            fed_samples_48k: 0,
            emitted_frames: 0,
        }
    }

    fn next_feed_pts_us(&self) -> i64 {
        self.stream_start_us
            + ((self.fed_samples_48k as i128 * 1_000_000) / AUDIO_SAMPLE_RATE_HZ as i128) as i64
    }

    fn record_fed_samples(&mut self, stereo_frames: usize) {
        self.fed_samples_48k += stereo_frames as u64;
    }

    fn next_emitted_frame_timing(&mut self) -> (i64, i64) {
        let cur_samples = self.emitted_frames as i128 * AAC_SAMPLES_PER_FRAME as i128;
        let next_samples = (self.emitted_frames + 1) as i128 * AAC_SAMPLES_PER_FRAME as i128;
        let pts_us =
            self.stream_start_us + ((cur_samples * 1_000_000) / AUDIO_SAMPLE_RATE_HZ as i128) as i64;
        let next_pts_us = self.stream_start_us
            + ((next_samples * 1_000_000) / AUDIO_SAMPLE_RATE_HZ as i128) as i64;
        self.emitted_frames += 1;
        (pts_us, next_pts_us - pts_us)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WatchedProcessState {
    game_pid: u32,
    voice_pid: Option<u32>,
    is_process_loopback: bool,
}

fn warn_throttled(last_warn_at: &mut Option<Instant>, build_msg: impl FnOnce() -> String) {
    if last_warn_at.map_or(true, |t| t.elapsed() >= Duration::from_secs(5)) {
        *last_warn_at = Some(Instant::now());
        tracing::warn!("{}", build_msg());
    }
}

fn update_smoothed_peak_db(peak_atom: &AtomicU32, sample_db: f32) {
    let target = if sample_db.is_finite() {
        sample_db.clamp(-96.0, 0.0)
    } else {
        -96.0
    };
    let prev = f32::from_bits(peak_atom.load(Ordering::Relaxed));
    let next = if target >= prev {
        prev + (target - prev) * 0.65
    } else {
        prev + (target - prev) * 0.15
    }
    .clamp(-96.0, 0.0);
    peak_atom.store(next.to_bits(), Ordering::Relaxed);
}

fn open_game_render_fallback(
    voice_exes: &[String],
    watched_game_pid: u32,
    track_name: &Arc<str>,
    last_warn_at: &mut Option<Instant>,
) -> (Result<IAudioClient>, WatchedProcessState) {
    let voice_pid = find_root_pid_for_executable(voice_exes).map(|(p, _)| p);
    if let Some(vp) = voice_pid {
        match activate_process_loopback(vp, false) {
            Ok(c) => {
                return (
                    Ok(c),
                    WatchedProcessState {
                        game_pid: watched_game_pid,
                        voice_pid: Some(vp),
                        is_process_loopback: true,
                    },
                );
            }
            Err(e) => {
                warn_throttled(last_warn_at, || {
                    format!(
                        "Track {track_name}: fallback activate_process_loopback(voice_pid={vp}, exclude=true) failed: {e:#}; trying default render endpoint"
                    )
                });
            }
        }
    }
    (
        open_default_endpoint(false, None),
        WatchedProcessState {
            game_pid: watched_game_pid,
            voice_pid: None,
            is_process_loopback: false,
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn run_track_loop(
    track_index: u8,
    track_name: Arc<str>,
    target: AudioTrackTarget,
    voice_exes: Vec<String>,
    aac_bitrate_kbps: u32,
    stop: Arc<AtomicBool>,
    peak_atom: Arc<AtomicU32>,
    tx: Sender<EncodedAudioPacket>,
) {
    let _com_guard = ComInitGuard::init_multithreaded();

    let mut encoder = match MfAacEncoder::new(aac_bitrate_kbps) {
        Ok(e) => e,
        Err(e) => {
            tracing::error!("Track {track_name}: failed to initialize MF AAC encoder: {e:#}");
            return;
        }
    };

    let silence_frame = vec![0i16; (AAC_SAMPLES_PER_FRAME as usize) * 2];
    let mut aac_scratch: Vec<Vec<u8>> = Vec::with_capacity(4);
    let mut pcm_scratch: Vec<i16> = Vec::with_capacity(4096);
    let mut clock = AudioTimelineClock::new(qpc_now_us());
    let mut next_retry_at = Instant::now();
    let mut last_logged_voice_pid: Option<u32> = None;
    let mut last_warn_at: Option<Instant> = None;

    while !stop.load(Ordering::Relaxed) {
        if Instant::now() < next_retry_at {
            if !catch_up_silence(
                &mut encoder,
                &mut clock,
                track_index,
                &track_name,
                &silence_frame,
                &mut aac_scratch,
                &peak_atom,
                &tx,
                &stop,
                ONE_AAC_FRAME_US,
            ) {
                break;
            }
            thread::sleep(Duration::from_millis(MAX_LOOP_SLEEP_MS));
            continue;
        }

        let (client_res, watched) = match &target {
            AudioTrackTarget::GameProcess(pid_atom) => {
                let pid = pid_atom.load(Ordering::Relaxed);
                if pid > 0 {
                    match activate_process_loopback(pid, true) {
                        Ok(c) => (
                            Ok(c),
                            WatchedProcessState {
                                game_pid: pid,
                                voice_pid: None,
                                is_process_loopback: true,
                            },
                        ),
                        Err(e) => {
                            warn_throttled(&mut last_warn_at, || {
                                format!(
                                    "Track {track_name}: activate_process_loopback(pid={pid}, include=true) failed: {e:#}; falling back to system render loopback"
                                )
                            });
                            open_game_render_fallback(
                                &voice_exes,
                                pid,
                                &track_name,
                                &mut last_warn_at,
                            )
                        }
                    }
                } else {
                    (
                        open_default_endpoint(false, None),
                        WatchedProcessState {
                            game_pid: 0,
                            voice_pid: None,
                            is_process_loopback: false,
                        },
                    )
                }
            }
            AudioTrackTarget::VoiceApps(exes) => {
                if let Some((root_pid, exe)) = find_root_pid_for_executable(exes) {
                    if last_logged_voice_pid != Some(root_pid) {
                        tracing::debug!(
                            "Track {track_name}: attached to {exe} root PID {root_pid}"
                        );
                        last_logged_voice_pid = Some(root_pid);
                    }
                    (
                        activate_process_loopback(root_pid, true),
                        WatchedProcessState {
                            game_pid: 0,
                            voice_pid: Some(root_pid),
                            is_process_loopback: true,
                        },
                    )
                } else {
                    last_logged_voice_pid = None;
                    if !catch_up_silence(
                        &mut encoder,
                        &mut clock,
                        track_index,
                        &track_name,
                        &silence_frame,
                        &mut aac_scratch,
                        &peak_atom,
                        &tx,
                        &stop,
                        ONE_AAC_FRAME_US,
                    ) {
                        break;
                    }
                    next_retry_at = Instant::now() + Duration::from_millis(250);
                    thread::sleep(Duration::from_millis(MAX_LOOP_SLEEP_MS));
                    continue;
                }
            }
            AudioTrackTarget::Microphone(dev_id) => (
                open_default_endpoint(true, dev_id.as_deref()),
                WatchedProcessState {
                    game_pid: 0,
                    voice_pid: None,
                    is_process_loopback: false,
                },
            ),
            AudioTrackTarget::OtherDesktop(pid_atom) => {
                let game_pid = pid_atom.load(Ordering::Relaxed);
                if game_pid > 0 {
                    (
                        activate_process_loopback(game_pid, false),
                        WatchedProcessState {
                            game_pid,
                            voice_pid: None,
                            is_process_loopback: true,
                        },
                    )
                } else {
                    // DxgiMonitor / desktop standby mode: capture system loopback excluding
                    // active voice app tree (if running) or LumaClip's own PID tree.
                    let voice_pid = find_root_pid_for_executable(&voice_exes).map(|(p, _)| p);
                    let exclude_pid = voice_pid.unwrap_or_else(std::process::id);
                    match activate_process_loopback(exclude_pid, false) {
                        Ok(c) => (
                            Ok(c),
                            WatchedProcessState {
                                game_pid: 0,
                                voice_pid,
                                is_process_loopback: true,
                            },
                        ),
                        Err(e) => {
                            warn_throttled(&mut last_warn_at, || {
                                format!(
                                    "Track {track_name}: activate_process_loopback(exclude_pid={exclude_pid}, exclude=true) failed: {e:#}; falling back to default render endpoint"
                                )
                            });
                            (
                                open_default_endpoint(false, None),
                                WatchedProcessState {
                                    game_pid: 0,
                                    voice_pid,
                                    is_process_loopback: false,
                                },
                            )
                        }
                    }
                }
            }
        };

        let client = match client_res {
            Ok(c) => c,
            Err(e) => {
                warn_throttled(&mut last_warn_at, || {
                    format!(
                        "Track {track_name}: audio endpoint open failed (game_pid={}, voice_pid={:?}, process_loopback={}): {e:#}",
                        watched.game_pid, watched.voice_pid, watched.is_process_loopback
                    )
                });
                if !catch_up_silence(
                    &mut encoder,
                    &mut clock,
                    track_index,
                    &track_name,
                    &silence_frame,
                    &mut aac_scratch,
                    &peak_atom,
                    &tx,
                    &stop,
                    ONE_AAC_FRAME_US,
                ) {
                    break;
                }
                next_retry_at = Instant::now() + Duration::from_millis(200);
                thread::sleep(Duration::from_millis(MAX_LOOP_SLEEP_MS));
                continue;
            }
        };

        let is_mic = matches!(target, AudioTrackTarget::Microphone(_));
        let pump_res = pump_wasapi_client(
            &client,
            is_mic,
            watched,
            track_index,
            &track_name,
            &target,
            &voice_exes,
            &silence_frame,
            &mut pcm_scratch,
            &mut aac_scratch,
            &mut clock,
            &mut encoder,
            &peak_atom,
            &stop,
            &tx,
        );

        if let Err(e) = pump_res {
            warn_throttled(&mut last_warn_at, || {
                format!(
                    "Track {track_name}: WASAPI init/capture failed (game_pid={}, voice_pid={:?}, process_loopback={}): {e:#}",
                    watched.game_pid, watched.voice_pid, watched.is_process_loopback
                )
            });

            // Resilient Game PID fallback: if Process Loopback failed during Initialize/Start,
            // immediately fall back to system render loopback so game clips never record dead silence.
            if matches!(target, AudioTrackTarget::GameProcess(_))
                && watched.game_pid > 0
                && watched.is_process_loopback
                && !stop.load(Ordering::Relaxed)
            {
                let (fb_res, fb_watched) = if watched.voice_pid.is_none() {
                    open_game_render_fallback(
                        &voice_exes,
                        watched.game_pid,
                        &track_name,
                        &mut last_warn_at,
                    )
                } else {
                    (
                        open_default_endpoint(false, None),
                        WatchedProcessState {
                            game_pid: watched.game_pid,
                            voice_pid: None,
                            is_process_loopback: false,
                        },
                    )
                };

                if let Ok(fb_client) = fb_res {
                    let fb_pump = pump_wasapi_client(
                        &fb_client,
                        false,
                        fb_watched,
                        track_index,
                        &track_name,
                        &target,
                        &voice_exes,
                        &silence_frame,
                        &mut pcm_scratch,
                        &mut aac_scratch,
                        &mut clock,
                        &mut encoder,
                        &peak_atom,
                        &stop,
                        &tx,
                    );
                    if let Err(fb_err) = fb_pump {
                        warn_throttled(&mut last_warn_at, || {
                            format!(
                                "Track {track_name}: fallback render capture failed (process_loopback={}): {fb_err:#}",
                                fb_watched.is_process_loopback
                            )
                        });
                        if fb_watched.is_process_loopback && !stop.load(Ordering::Relaxed) {
                            if let Ok(def_client) = open_default_endpoint(false, None) {
                                let def_watched = WatchedProcessState {
                                    game_pid: watched.game_pid,
                                    voice_pid: None,
                                    is_process_loopback: false,
                                };
                                if let Err(def_err) = pump_wasapi_client(
                                    &def_client,
                                    false,
                                    def_watched,
                                    track_index,
                                    &track_name,
                                    &target,
                                    &voice_exes,
                                    &silence_frame,
                                    &mut pcm_scratch,
                                    &mut aac_scratch,
                                    &mut clock,
                                    &mut encoder,
                                    &peak_atom,
                                    &stop,
                                    &tx,
                                ) {
                                    warn_throttled(&mut last_warn_at, || {
                                        format!(
                                            "Track {track_name}: default render endpoint fallback failed: {def_err:#}"
                                        )
                                    });
                                } else {
                                    continue;
                                }
                            }
                        }
                    } else {
                        continue;
                    }
                }
            }

            next_retry_at = Instant::now() + Duration::from_millis(100);
        }
    }
}

/// Initializes a `VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK` `IAudioClient` by probing candidate formats
/// in order of Windows 11 compatibility and returning the `ChannelFormat` accepted by `Initialize`.
fn initialize_process_loopback_client(client: &IAudioClient) -> Result<ChannelFormat> {
    unsafe {
        let mut ext_float_48k = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                nChannels: 2,
                nSamplesPerSec: 48_000,
                nAvgBytesPerSec: 48_000 * 2 * 4,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: (std::mem::size_of::<WAVEFORMATEXTENSIBLE>()
                    - std::mem::size_of::<WAVEFORMATEX>()) as u16,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: 32,
            },
            dwChannelMask: SPEAKER_FRONT_LEFT_RIGHT,
            SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
        };
        let mut pcm16_48k = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM_TAG,
            nChannels: 2,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 48_000 * 2 * 2,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut pcm16_44k = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM_TAG,
            nChannels: 2,
            nSamplesPerSec: 44_100,
            nAvgBytesPerSec: 44_100 * 2 * 2,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut float32_48k = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT_TAG,
            nChannels: 2,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 48_000 * 2 * 4,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };

        let candidates: [(&str, *const WAVEFORMATEX, ChannelFormat); 4] = [
            (
                "WAVEFORMATEXTENSIBLE(IEEE_FLOAT 48kHz 2ch 32-bit)",
                &mut ext_float_48k as *mut WAVEFORMATEXTENSIBLE as *const WAVEFORMATEX,
                ChannelFormat {
                    sample_rate: 48_000,
                    channels: 2,
                    is_float: true,
                    bits_per_sample: 32,
                },
            ),
            (
                "WAVEFORMATEX(PCM 48kHz 2ch 16-bit)",
                &mut pcm16_48k as *const WAVEFORMATEX,
                ChannelFormat {
                    sample_rate: 48_000,
                    channels: 2,
                    is_float: false,
                    bits_per_sample: 16,
                },
            ),
            (
                "WAVEFORMATEX(PCM 44.1kHz 2ch 16-bit)",
                &mut pcm16_44k as *const WAVEFORMATEX,
                ChannelFormat {
                    sample_rate: 44_100,
                    channels: 2,
                    is_float: false,
                    bits_per_sample: 16,
                },
            ),
            (
                "WAVEFORMATEX(IEEE_FLOAT 48kHz 2ch 32-bit)",
                &mut float32_48k as *const WAVEFORMATEX,
                ChannelFormat {
                    sample_rate: 48_000,
                    channels: 2,
                    is_float: true,
                    bits_per_sample: 32,
                },
            ),
        ];

        let flag_sets = [
            ("LOOPBACK", AUDCLNT_STREAMFLAGS_LOOPBACK),
            (
                "LOOPBACK|AUTOCONVERTPCM",
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            ),
        ];

        let mut errors = Vec::new();
        for (flag_label, flags) in flag_sets {
            for (fmt_label, fmt_ptr, ch_fmt) in candidates {
                match client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags,
                    500_000, // 50 ms buffer
                    0,
                    fmt_ptr,
                    None,
                ) {
                    Ok(()) => {
                        tracing::debug!(
                            "Process loopback initialized with {fmt_label} [{flag_label}]"
                        );
                        return Ok(ch_fmt);
                    }
                    Err(e) => {
                        errors.push(format!("{fmt_label} [{flag_label}]: {e:#}"));
                    }
                }
            }
        }

        Err(anyhow!(
            "IAudioClient::Initialize failed for all process loopback formats: {}",
            errors.join("; ")
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn pump_wasapi_client(
    client: &IAudioClient,
    is_mic: bool,
    watched: WatchedProcessState,
    track_index: u8,
    track_name: &Arc<str>,
    target: &AudioTrackTarget,
    voice_exes: &[String],
    silence_frame: &[i16],
    pcm_scratch: &mut Vec<i16>,
    aac_scratch: &mut Vec<Vec<u8>>,
    clock: &mut AudioTimelineClock,
    encoder: &mut MfAacEncoder,
    peak_atom: &Arc<AtomicU32>,
    stop: &Arc<AtomicBool>,
    tx: &Sender<EncodedAudioPacket>,
) -> Result<()> {
    unsafe {
        let ch_fmt = if watched.is_process_loopback {
            initialize_process_loopback_client(client)?
        } else {
            let p = client.GetMixFormat()?;
            let wfx = *p;
            let is_float = if wfx.wFormatTag == WAVE_FORMAT_EXTENSIBLE as u16 {
                let ext = *(p as *const WAVEFORMATEXTENSIBLE);
                ext.SubFormat.data1 == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_DATA1
            } else {
                wfx.wFormatTag == WAVE_FORMAT_IEEE_FLOAT_TAG
            };
            let ch_fmt = ChannelFormat {
                sample_rate: wfx.nSamplesPerSec,
                channels: wfx.nChannels,
                is_float,
                bits_per_sample: wfx.wBitsPerSample,
            };
            let flags = if is_mic { 0 } else { AUDCLNT_STREAMFLAGS_LOOPBACK };
            let init_res = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                500_000, // 50 ms buffer
                0,
                p,
                None,
            );
            CoTaskMemFree(Some(p as *const _));
            init_res.context("IAudioClient::Initialize failed")?;
            ch_fmt
        };

        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;

        let mut resampler = AudioResampler::new(ch_fmt, 48_000);
        let mut last_pid_poll = Instant::now();

        while !stop.load(Ordering::Relaxed) {
            // Immediate check for sticky Game PID change
            match target {
                AudioTrackTarget::GameProcess(atom) => {
                    if atom.load(Ordering::Relaxed) != watched.game_pid {
                        break;
                    }
                }
                AudioTrackTarget::OtherDesktop(atom) => {
                    if atom.load(Ordering::Relaxed) != watched.game_pid {
                        break;
                    }
                }
                _ => {}
            }

            // Periodic poll (~750ms) for VoiceApps restart/exit or OtherDesktop voice exclusion in DXGI mode
            if last_pid_poll.elapsed() >= Duration::from_millis(750) {
                last_pid_poll = Instant::now();
                match target {
                    AudioTrackTarget::VoiceApps(exes) => {
                        let current_voice_pid =
                            find_root_pid_for_executable(exes).map(|(p, _)| p);
                        if current_voice_pid != watched.voice_pid {
                            tracing::debug!(
                                "Track {track_name}: voice PID changed ({:?} -> {:?}), re-attaching",
                                watched.voice_pid,
                                current_voice_pid
                            );
                            break;
                        }
                    }
                    AudioTrackTarget::OtherDesktop(_) if watched.game_pid == 0 => {
                        let current_voice_pid =
                            find_root_pid_for_executable(voice_exes).map(|(p, _)| p);
                        if current_voice_pid != watched.voice_pid {
                            break;
                        }
                    }
                    _ => {}
                }
            }

            let mut pkt_len = capture.GetNextPacketSize()?;
            if pkt_len == 0 {
                if !catch_up_silence(
                    encoder,
                    clock,
                    track_index,
                    track_name,
                    silence_frame,
                    aac_scratch,
                    peak_atom,
                    tx,
                    stop,
                    ACTIVE_SILENCE_THRESHOLD_US,
                ) {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
                continue;
            }

            while pkt_len > 0 && !stop.load(Ordering::Relaxed) {
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut buf_flags = 0u32;
                capture.GetBuffer(
                    &mut data_ptr,
                    &mut num_frames,
                    &mut buf_flags,
                    None,
                    None,
                )?;

                let rms_db = if (buf_flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0
                    || data_ptr.is_null()
                {
                    let est = ((num_frames as u64 * AUDIO_SAMPLE_RATE_HZ)
                        / ch_fmt.sample_rate.max(1) as u64) as usize;
                    pcm_scratch.clear();
                    pcm_scratch.resize(est * 2, 0);
                    -96.0
                } else {
                    let byte_len = num_frames as usize
                        * ch_fmt.channels as usize
                        * (ch_fmt.bits_per_sample / 8) as usize;
                    let slice = std::slice::from_raw_parts(data_ptr, byte_len);
                    resampler.process_into(slice, num_frames as usize, pcm_scratch)
                };

                capture.ReleaseBuffer(num_frames)?;
                update_smoothed_peak_db(peak_atom, rms_db);

                let stereo_frames = pcm_scratch.len() / 2;
                if stereo_frames > 0 {
                    clock.record_fed_samples(stereo_frames);
                    if encoder.encode_into(pcm_scratch, aac_scratch).is_ok() {
                        for frame in aac_scratch.drain(..) {
                            let (pts_us, duration_us) = clock.next_emitted_frame_timing();
                            if !send_packet_with_backpressure(
                                tx,
                                stop,
                                EncodedAudioPacket {
                                    track_index,
                                    track_name: Arc::clone(track_name),
                                    data: frame,
                                    pts_us,
                                    duration_us,
                                    rms_db,
                                },
                            ) {
                                let _ = client.Stop();
                                return Ok(());
                            }
                        }
                    }
                }

                pkt_len = capture.GetNextPacketSize()?;
            }
        }

        let _ = client.Stop();
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn catch_up_silence(
    encoder: &mut MfAacEncoder,
    clock: &mut AudioTimelineClock,
    track_index: u8,
    track_name: &Arc<str>,
    silence_pcm: &[i16],
    aac_scratch: &mut Vec<Vec<u8>>,
    peak_atom: &AtomicU32,
    tx: &Sender<EncodedAudioPacket>,
    stop: &Arc<AtomicBool>,
    min_lag_us: i64,
) -> bool {
    let now_us = qpc_now_us();
    let behind_us = now_us - clock.next_feed_pts_us();
    if behind_us < min_lag_us {
        return true;
    }

    // Keep a 1-frame cushion when actively pumping WASAPI so 10-20ms OS scheduling jitter
    // doesn't push fed_samples ahead of wall-clock QPC.
    let target_catchup_us = if min_lag_us > ONE_AAC_FRAME_US {
        behind_us - (ONE_AAC_FRAME_US - 1)
    } else {
        behind_us
    };

    let frames_needed =
        ((target_catchup_us as i128 * AUDIO_SAMPLE_RATE_HZ as i128)
            / (AAC_SAMPLES_PER_FRAME as i128 * 1_000_000))
            .clamp(0, 64) as usize;

    for _ in 0..frames_needed {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        update_smoothed_peak_db(peak_atom, -96.0);
        clock.record_fed_samples(AAC_SAMPLES_PER_FRAME as usize);
        if encoder.encode_into(silence_pcm, aac_scratch).is_ok() {
            for frame in aac_scratch.drain(..) {
                let (pts_us, duration_us) = clock.next_emitted_frame_timing();
                if !send_packet_with_backpressure(
                    tx,
                    stop,
                    EncodedAudioPacket {
                        track_index,
                        track_name: Arc::clone(track_name),
                        data: frame,
                        pts_us,
                        duration_us,
                        rms_db: -96.0,
                    },
                ) {
                    return false;
                }
            }
        }
    }

    true
}

fn send_packet_with_backpressure(
    tx: &Sender<EncodedAudioPacket>,
    stop: &Arc<AtomicBool>,
    mut pkt: EncodedAudioPacket,
) -> bool {
    match tx.try_send(pkt) {
        Ok(()) => return true,
        Err(TrySendError::Disconnected(_)) => return false,
        Err(TrySendError::Full(returned)) => pkt = returned,
    }

    // Bounded backpressure wait (checks stop_flag every 10 ms)
    for _ in 0..20 {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        match tx.send_timeout(pkt, Duration::from_millis(10)) {
            Ok(()) => return true,
            Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => return false,
            Err(crossbeam_channel::SendTimeoutError::Timeout(returned)) => pkt = returned,
        }
    }

    // Channel saturated for >200 ms: drop oldest/excess rather than deadlocking WASAPI capture
    tracing::debug!(
        "Audio channel saturated for track {} — dropping packet after 200ms backpressure",
        pkt.track_name
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_timeline_clock_increments_rationally_without_aliasing() {
        let start = 1_000_000i64;
        let mut clock = AudioTimelineClock::new(start);
        let mut prev_pts = None;
        let mut total_dur = 0i64;

        // 3000 AAC frames = 3,072,000 samples @ 48 kHz = exactly 64.000000 seconds
        for _ in 0..3000 {
            let (pts, dur) = clock.next_emitted_frame_timing();
            if let Some(p) = prev_pts {
                assert!(pts > p, "PTS aliased or went backward: {p} -> {pts}");
            }
            assert!(dur == 21_333 || dur == 21_334, "unexpected frame dur {dur}");
            prev_pts = Some(pts);
            total_dur += dur;
        }

        assert_eq!(total_dur, 64_000_000);
    }

    #[test]
    fn list_input_devices_enumerates_without_error() {
        let devices = list_input_devices().expect("list_input_devices should succeed");
        let default_count = devices.iter().filter(|d| d.is_default).count();
        assert!(default_count <= 1, "at most one default capture device");
        for d in &devices {
            assert!(!d.id.is_empty());
            assert!(!d.name.is_empty());
        }
    }

    #[test]
    fn process_loopback_activates_and_initializes_on_windows_11() {
        let _com = ComInitGuard::init_multithreaded();
        let client = activate_process_loopback(std::process::id(), true)
            .expect("activate_process_loopback(self, include=true) should succeed on Windows 11");
        let ch_fmt = initialize_process_loopback_client(&client)
            .expect("initialize_process_loopback_client should accept a valid format");
        eprintln!("Windows 11 Process Loopback initialized format: {:?}", ch_fmt);
        assert!(
            ch_fmt.sample_rate == 48_000 || ch_fmt.sample_rate == 44_100,
            "unexpected process loopback sample_rate {}",
            ch_fmt.sample_rate
        );
        assert_eq!(ch_fmt.channels, 2);
        unsafe {
            let capture: IAudioCaptureClient = client
                .GetService()
                .expect("IAudioClient::GetService::<IAudioCaptureClient>() should succeed");
            client.Start().expect("IAudioClient::Start() should succeed");
            let _pkt_len = capture
                .GetNextPacketSize()
                .expect("IAudioCaptureClient::GetNextPacketSize() should succeed");
            let _ = client.Stop();
        }
    }

    #[test]
    fn peak_db_smoother_attacks_and_decays_smoothly() {
        let atom = AtomicU32::new((-96.0_f32).to_bits());
        update_smoothed_peak_db(&atom, -6.0);
        let after_attack = f32::from_bits(atom.load(Ordering::Relaxed));
        assert!(after_attack > -45.0 && after_attack < -6.0, "got {after_attack}");

        for _ in 0..10 {
            update_smoothed_peak_db(&atom, -6.0);
        }
        let settled = f32::from_bits(atom.load(Ordering::Relaxed));
        assert!((settled - (-6.0)).abs() < 0.1, "got {settled}");

        update_smoothed_peak_db(&atom, -96.0);
        let after_decay = f32::from_bits(atom.load(Ordering::Relaxed));
        assert!(after_decay < settled && after_decay > -30.0, "got {after_decay}");
    }
}
