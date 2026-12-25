//! Windows' sound service: its devices, and the streams that listen to a device or a program.

use crate::mf_aac::ComInitGuard;
use crate::resampler::{AudioResampler, ChannelFormat};
use anyhow::{anyhow, Context, Result};
use parking_lot::Mutex;
use std::sync::Arc;
use windows::core::{implement, Interface, IUnknown, GUID, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceCollection, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, DEVICE_STATE_ACTIVE,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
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
/// How much sound Windows should keep for a stream that is not read: 1 s, in units of 100 ns.
/// It makes nothing slower and is there for the moments when a game keeps every core busy.
///
/// Windows does so for a device. For the sound of a program it keeps 30 ms whatever it is
/// asked for (measured on Windows 11, for 0 to 2 s, with and without events) and does not
/// say when it drops something, so such a stream has to be read every 10 ms.
const BUFFER_100NS: i64 = 10_000_000;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Enumerates active Windows WASAPI audio capture endpoints (`eCapture`, `DEVICE_STATE_ACTIVE`)
/// and marks the default `eConsole` endpoint.
pub fn list_input_devices() -> Result<Vec<AudioDeviceInfo>> {
    let _com = ComInitGuard::init_multithreaded();
    unsafe {
        let default_id = default_endpoint_id(true);
        let collection: IMMDeviceCollection = device_enumerator()?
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
            let name = friendly_name(&dev).unwrap_or_else(|| id.clone());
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

fn device_enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe {
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .context("Failed to create MMDeviceEnumerator")
    }
}

/// The name Windows shows for a device. It knows the one of an unplugged device too.
fn friendly_name(device: &IMMDevice) -> Option<String> {
    let name = unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        store.GetValue(&PKEY_Device_FriendlyName).ok()?.to_string()
    };
    Some(name.trim().to_string()).filter(|name| !name.is_empty())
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

/// A sound device, to be opened with [`Stream::of_device`].
pub(crate) struct Device {
    device: IMMDevice,
    /// A microphone; otherwise something that plays sound.
    is_mic: bool,
    pub(crate) name: String,
}

impl Device {
    fn new(device: IMMDevice, is_mic: bool) -> Self {
        let name = friendly_name(&device).unwrap_or_else(|| {
            if is_mic { "The microphone" } else { "The sound output" }.to_string()
        });
        Self {
            device,
            is_mic,
            name,
        }
    }

    /// The microphone, or the sound output, that Windows uses unless told otherwise.
    pub(crate) fn default(is_mic: bool) -> Result<Self> {
        let flow = if is_mic { eCapture } else { eRender };
        let device = unsafe { device_enumerator()?.GetDefaultAudioEndpoint(flow, eConsole)? };
        Ok(Self::new(device, is_mic))
    }

    /// The microphone with this ID, and whether it is plugged in and enabled. Windows
    /// remembers the ones that are not.
    pub(crate) fn microphone(id: &str) -> Option<(Self, bool)> {
        let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let device = device_enumerator().ok()?.GetDevice(PCWSTR(wide.as_ptr())).ok()?;
            let connected = device.GetState().is_ok_and(|s| s == DEVICE_STATE_ACTIVE);
            Some((Self::new(device, true), connected))
        }
    }
}

/// Endpoint ID of the current default device for one direction, if there is one.
fn default_endpoint_id(capture: bool) -> Option<String> {
    unsafe {
        device_enumerator()
            .ok()?
            .GetDefaultAudioEndpoint(if capture { eCapture } else { eRender }, eConsole)
            .ok()
            .and_then(|dev| dev.GetId().ok())
            .map(|p| pwstr_to_string_and_free(p))
            .filter(|s| !s.is_empty())
    }
}

/// Lets a running endpoint stream notice that it is no longer on the right device. Windows
/// raises no error when the default device changes while the old one stays connected, so
/// without this a headset plugged in mid-session was ignored until the next game.
pub(crate) struct EndpointWatch {
    capture: bool,
    default_id_at_open: Option<String>,
    configured_mic: Option<String>,
    configured_mic_was_active: bool,
}

impl EndpointWatch {
    /// `configured_mic`: the ID of the microphone the user chose, for a microphone stream.
    pub(crate) fn new(is_mic: bool, configured_mic: Option<&str>) -> Self {
        Self {
            capture: is_mic,
            default_id_at_open: default_endpoint_id(is_mic),
            configured_mic: configured_mic.map(str::to_string),
            configured_mic_was_active: configured_mic.is_some_and(endpoint_is_active),
        }
    }

    pub(crate) fn should_reopen(&self) -> bool {
        // Only asked while the stream runs on the default device instead.
        let configured_active_now = !self.configured_mic_was_active
            && self.configured_mic.as_deref().is_some_and(endpoint_is_active);
        endpoint_stream_is_stale(
            self.configured_mic.is_some(),
            self.configured_mic_was_active,
            configured_active_now,
            self.default_id_at_open.as_deref(),
            default_endpoint_id(self.capture).as_deref(),
        )
    }
}

/// True when the microphone with this ID is plugged in and enabled.
fn endpoint_is_active(device_id: &str) -> bool {
    Device::microphone(device_id).is_some_and(|(_, connected)| connected)
}

/// The decision behind [`EndpointWatch::should_reopen`], separated from the COM calls.
fn endpoint_stream_is_stale(
    has_configured_mic: bool,
    configured_was_active_at_open: bool,
    configured_active_now: bool,
    default_at_open: Option<&str>,
    default_now: Option<&str>,
) -> bool {
    if has_configured_mic {
        if configured_was_active_at_open {
            // Capturing the chosen microphone: WASAPI reports its removal as an error.
            return false;
        }
        if configured_active_now {
            return true; // the chosen microphone is back: return to it
        }
    }
    // On the default device: follow Windows when it switches to another one.
    default_now.is_some() && default_now != default_at_open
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
                    BUFFER_100NS,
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

/// An open stream: the sound of a device or of some programs, as 48 kHz stereo. Closed when
/// dropped, and with the last one on a microphone Windows takes its microphone sign away.
pub(crate) struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    format: ChannelFormat,
    resampler: AudioResampler,
    /// One packet, converted.
    pcm: Vec<i16>,
}

impl Stream {
    /// The sound of one program and of all the processes it started; without `include`, the
    /// sound of everything else.
    pub(crate) fn of_program(pid: u32, include: bool) -> Result<Self> {
        let client = activate_process_loopback(pid, include)?;
        let format = initialize_process_loopback_client(&client)?;
        Self::start(client, format)
    }

    /// What a microphone hears, or what goes to a sound output.
    pub(crate) fn of_device(device: &Device) -> Result<Self> {
        unsafe {
            let client: IAudioClient = device.device.Activate(CLSCTX_ALL, None)?;
            let p = client.GetMixFormat()?;
            let wfx = *p;
            let is_float = if wfx.wFormatTag == WAVE_FORMAT_EXTENSIBLE as u16 {
                let ext = *(p as *const WAVEFORMATEXTENSIBLE);
                ext.SubFormat.data1 == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_DATA1
            } else {
                wfx.wFormatTag == WAVE_FORMAT_IEEE_FLOAT_TAG
            };
            let format = ChannelFormat {
                sample_rate: wfx.nSamplesPerSec,
                channels: wfx.nChannels,
                is_float,
                bits_per_sample: wfx.wBitsPerSample,
            };
            let flags = if device.is_mic { 0 } else { AUDCLNT_STREAMFLAGS_LOOPBACK };
            let init_res =
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_100NS, 0, p, None);
            CoTaskMemFree(Some(p as *const _));
            init_res.context("IAudioClient::Initialize failed")?;
            Self::start(client, format)
        }
    }

    fn start(client: IAudioClient, format: ChannelFormat) -> Result<Self> {
        let capture: IAudioCaptureClient = unsafe { client.GetService()? };
        unsafe { client.Start()? };
        Ok(Self {
            client,
            capture,
            format,
            resampler: AudioResampler::new(format, 48_000),
            pcm: Vec::with_capacity(4096),
        })
    }

    /// Takes all that has arrived and appends it to `run`. Returns how loud its loudest packet
    /// is, in dB. What came before an error is in `run` too.
    pub(crate) fn read(&mut self, run: &mut Vec<i16>) -> Result<f32> {
        let mut loudest_db = -96.0_f32;
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                self.capture
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)?;
                let frames = num_frames as usize;
                if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null() {
                    self.resampler.process_silence_into(frames, &mut self.pcm);
                } else {
                    let frame_bytes =
                        self.format.channels as usize * (self.format.bits_per_sample / 8) as usize;
                    let bytes = std::slice::from_raw_parts(data_ptr, frames * frame_bytes);
                    let rms_db = self.resampler.process_into(bytes, frames, &mut self.pcm);
                    loudest_db = loudest_db.max(rms_db);
                }
                self.capture.ReleaseBuffer(num_frames)?;
                run.extend_from_slice(&self.pcm);
            }
        }
        Ok(loudest_db)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_stream_follows_the_default_device_and_returns_to_the_chosen_mic() {
        // Default device (no microphone chosen): reopen only when the default changes.
        assert!(!endpoint_stream_is_stale(false, false, false, Some("a"), Some("a")));
        assert!(endpoint_stream_is_stale(false, false, false, Some("a"), Some("b")));
        // No default device at the moment (all unplugged): nothing better to open.
        assert!(!endpoint_stream_is_stale(false, false, false, Some("a"), None));

        // Chosen microphone in use: left alone even if the default device changes.
        assert!(!endpoint_stream_is_stale(true, true, true, Some("a"), Some("b")));
        // Chosen microphone was missing, so the default is in use: go back when it returns,
        // and follow the default meanwhile.
        assert!(endpoint_stream_is_stale(true, false, true, Some("a"), Some("a")));
        assert!(!endpoint_stream_is_stale(true, false, false, Some("a"), Some("a")));
        assert!(endpoint_stream_is_stale(true, false, false, Some("a"), Some("b")));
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
}
