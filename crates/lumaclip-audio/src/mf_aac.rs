use anyhow::{Context, Result};
use std::mem::ManuallyDrop;
use windows::core::GUID;
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::Media::MediaFoundation::{
    IMFMediaBuffer, IMFMediaType, IMFSample, IMFTransform, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFShutdown, MFStartup, MFAudioFormat_AAC,
    MFAudioFormat_PCM, MFMediaType_Audio, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED,
};

/// Standard 2-byte ISO 14496-3 `AudioSpecificConfig` for AAC-LC, 48 kHz, 2 channels (Stereo).
/// Bits: objectType=2 (00010), freqIdx=3 (0011), chanCfg=2 (0010), frameLen=0 (000) -> 0x11 0x90.
pub const AAC_LC_48KHZ_STEREO_ASC: [u8; 2] = [0x11, 0x90];

/// `CLSID_AACMFTEncoder` = `{93AF0C51-2275-45d2-A35B-F2BA21CAED00}`
const CLSID_AAC_MFT_ENCODER: GUID = GUID::from_u128(0x93af0c51_2275_45d2_a35b_f2ba21caed00);

/// RAII guard for `CoInitializeEx` / `CoUninitialize` pairing on the current thread.
pub(crate) struct ComInitGuard {
    should_uninit: bool,
}

impl ComInitGuard {
    pub(crate) fn init_multithreaded() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let should_uninit = hr == S_OK || hr == S_FALSE;
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            tracing::debug!("CoInitializeEx warning: {hr:?}");
        }
        Self { should_uninit }
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct MfSessionGuard {
    started: bool,
}

impl MfSessionGuard {
    fn startup() -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, 0).context("MFStartup failed")?;
        }
        Ok(Self { started: true })
    }
}

impl Drop for MfSessionGuard {
    fn drop(&mut self) {
        if self.started {
            unsafe {
                let _ = MFShutdown();
            }
        }
    }
}

/// Zero-dependency Windows Media Foundation AAC-LC encoder (48 kHz Stereo).
pub struct MfAacEncoder {
    mft: IMFTransform,
    out_sample: IMFSample,
    out_buf: IMFMediaBuffer,
    sample_rate: u32,
    bitrate_kbps: u32,
    pcm_queue: Vec<i16>,
    pcm_read_pos: usize,
    next_pts_100ns: i64,
    eos_sent: bool,
    /// Lets a test see what happens when Windows' encoder fails.
    #[cfg(test)]
    pub(crate) fail_next: bool,
    // Drop order: COM/MF objects above are released BEFORE MFShutdown and CoUninitialize below.
    _mf_guard: MfSessionGuard,
    _com_guard: ComInitGuard,
}

impl MfAacEncoder {
    pub fn new(bitrate_kbps: u32) -> Result<Self> {
        let sample_rate = 48_000u32;
        let channels = 2u32;
        let bytes_per_sec = lumaclip_core::nearest_aac_kbps(bitrate_kbps) * 1000 / 8;

        let com_guard = ComInitGuard::init_multithreaded();
        let mf_guard = MfSessionGuard::startup()?;

        unsafe {
            let mft: IMFTransform =
                CoCreateInstance(&CLSID_AAC_MFT_ENCODER, None, CLSCTX_INPROC_SERVER)
                    .context("Failed to instantiate Windows CLSID_AACMFTEncoder")?;

            // Output: Raw AAC-LC (payload type 0 = raw frames for MP4 `mp4a`)
            let out_type: IMFMediaType = MFCreateMediaType()?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            out_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            out_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)?;
            out_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
            out_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_sec)?;
            out_type.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?; // Raw AAC access units
            out_type.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?; // AAC-LC L2
            mft.SetOutputType(0, &out_type, 0)
                .context("MF AAC SetOutputType failed")?;

            // Input: 48 kHz Stereo 16-bit PCM
            let in_type: IMFMediaType = MFCreateMediaType()?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            in_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            in_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)?;
            in_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
            mft.SetInputType(0, &in_type, 0)
                .context("MF AAC SetInputType failed")?;

            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            // Pre-allocate reusable output sample & buffer
            let out_buf: IMFMediaBuffer = MFCreateMemoryBuffer(8192)?;
            let out_sample: IMFSample = MFCreateSample()?;
            out_sample.AddBuffer(&out_buf)?;

            Ok(Self {
                mft,
                out_sample,
                out_buf,
                sample_rate,
                bitrate_kbps,
                pcm_queue: Vec::with_capacity(4096),
                pcm_read_pos: 0,
                next_pts_100ns: 0,
                eos_sent: false,
                #[cfg(test)]
                fail_next: false,
                _mf_guard: mf_guard,
                _com_guard: com_guard,
            })
        }
    }

    /// Replaces the underlying encoder with a fresh one. After a failed call the transform
    /// can be left refusing all further input, which would silence the track for the rest
    /// of the session.
    pub fn reset(&mut self) -> Result<()> {
        *self = Self::new(self.bitrate_kbps)?;
        Ok(())
    }

    /// Feeds 48 kHz Stereo interleaved `i16` PCM samples and returns zero or more encoded
    /// raw AAC-LC frames (each representing 1024 audio frames = 21.333 ms).
    pub fn encode(&mut self, pcm_i16: &[i16]) -> Result<Vec<Vec<u8>>> {
        let mut packets = Vec::new();
        self.encode_into(pcm_i16, &mut packets)?;
        Ok(packets)
    }

    /// Zero-scratch-vector variant of [`MfAacEncoder::encode`] that clears and appends encoded
    /// AAC-LC frames into `out_packets`.
    pub fn encode_into(&mut self, pcm_i16: &[i16], out_packets: &mut Vec<Vec<u8>>) -> Result<()> {
        out_packets.clear();
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next) {
            return Err(anyhow::anyhow!("asked to fail"));
        }
        self.pcm_queue.extend_from_slice(pcm_i16);
        // 1024 stereo frames = 2048 i16 samples = 4096 bytes
        const CHUNK_SAMPLES: usize = 1024 * 2;
        let dur_100ns = (1024i64 * 10_000_000) / self.sample_rate as i64;
        let byte_len = (CHUNK_SAMPLES * std::mem::size_of::<i16>()) as u32;

        while self.pcm_queue.len() - self.pcm_read_pos >= CHUNK_SAMPLES {
            let chunk = &self.pcm_queue[self.pcm_read_pos..self.pcm_read_pos + CHUNK_SAMPLES];
            self.pcm_read_pos += CHUNK_SAMPLES;

            unsafe {
                // Per-chunk input buffer cleanly released via Rust Drop after ProcessInput
                // (safe even if MFT retains an internal reference until next ProcessOutput).
                let buf: IMFMediaBuffer = MFCreateMemoryBuffer(byte_len)?;
                let mut ptr: *mut u8 = std::ptr::null_mut();
                buf.Lock(&mut ptr, None, None)?;
                std::ptr::copy_nonoverlapping(chunk.as_ptr() as *const u8, ptr, byte_len as usize);
                buf.Unlock()?;
                buf.SetCurrentLength(byte_len)?;

                let sample: IMFSample = MFCreateSample()?;
                sample.AddBuffer(&buf)?;
                sample.SetSampleTime(self.next_pts_100ns)?;
                sample.SetSampleDuration(dur_100ns)?;
                self.next_pts_100ns += dur_100ns;

                self.mft.ProcessInput(0, &sample, 0)?;
                self.drain_output(out_packets)?;
            }
        }

        if self.pcm_read_pos == self.pcm_queue.len() {
            self.pcm_queue.clear();
            self.pcm_read_pos = 0;
        } else if self.pcm_read_pos >= 8192 {
            self.pcm_queue.drain(..self.pcm_read_pos);
            self.pcm_read_pos = 0;
        }

        Ok(())
    }

    /// Pads any trailing partial PCM samples (< 1024 stereo frames) with silence,
    /// signals end-of-stream / drain to the Media Foundation AAC MFT, and returns all
    /// remaining buffered AAC-LC frames.
    pub fn flush(&mut self) -> Result<Vec<Vec<u8>>> {
        let mut out_packets = Vec::new();
        const CHUNK_SAMPLES: usize = 1024 * 2;
        let rem = self.pcm_queue.len().saturating_sub(self.pcm_read_pos);
        if rem > 0 {
            let pad = (CHUNK_SAMPLES - (rem % CHUNK_SAMPLES)) % CHUNK_SAMPLES;
            if pad > 0 {
                self.pcm_queue.resize(self.pcm_queue.len() + pad, 0);
            }
            self.encode_into(&[], &mut out_packets)?;
        }

        if !self.eos_sent {
            self.eos_sent = true;
            unsafe {
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
                self.drain_output(&mut out_packets)?;
            }
        }

        Ok(out_packets)
    }

    unsafe fn drain_output(&mut self, out_packets: &mut Vec<Vec<u8>>) -> Result<()> {
        loop {
            self.out_buf.SetCurrentLength(0)?;
            let mut out_data = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(Some(self.out_sample.clone())),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;

            let res = self.mft.ProcessOutput(0, &mut out_data, &mut status);
            // Take ownership of both COM pointers so they are properly Released (no leak!)
            let returned_sample = ManuallyDrop::take(&mut out_data[0].pSample);
            let _returned_events = ManuallyDrop::take(&mut out_data[0].pEvents);

            match res {
                Ok(()) => {
                    let sample_ref = returned_sample.as_ref().unwrap_or(&self.out_sample);
                    let media_buf = sample_ref.ConvertToContiguousBuffer()?;
                    let mut p: *mut u8 = std::ptr::null_mut();
                    let mut cur_len = 0u32;
                    media_buf.Lock(&mut p, None, Some(&mut cur_len))?;
                    if cur_len > 0 && !p.is_null() {
                        let slice = std::slice::from_raw_parts(p, cur_len as usize);
                        out_packets.push(slice.to_vec());
                    }
                    media_buf.Unlock()?;
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

impl Drop for MfAacEncoder {
    fn drop(&mut self) {
        if !self.eos_sent {
            self.eos_sent = true;
            unsafe {
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_stereo_pcm_without_com_leaks() {
        let mut enc = MfAacEncoder::new(192).expect("MF AAC encoder init");
        let silence = vec![0i16; 1024 * 2];
        let mut total_frames = 0usize;
        for _ in 0..8 {
            let pkts = enc.encode(&silence).expect("encode chunk");
            for p in &pkts {
                assert!(!p.is_empty());
            }
            total_frames += pkts.len();
        }
        let flushed = enc.flush().expect("flush");
        total_frames += flushed.len();
        assert!(total_frames >= 8, "expected >=8 AAC frames after flush, got {total_frames}");
    }
}
