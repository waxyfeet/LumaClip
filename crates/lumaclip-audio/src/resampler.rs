/// Source PCM channel layout & sample format reported by WASAPI.
#[derive(Debug, Clone, Copy)]
pub struct ChannelFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub is_float: bool,
    pub bits_per_sample: u16,
}

/// Zero crossings of the sinc on each side of its centre.
const SINC_ZERO_CROSSINGS: f64 = 24.0;
/// The cut-off, as a share of the lower of the two Nyquist rates. The rest is the
/// transition band: at 44.1 kHz in, the response is flat to about 18 kHz and 80 dB down
/// from about 22.3 kHz.
const CUTOFF_SHARE: f64 = 0.92;
/// Kaiser window shape for about 80 dB of stop-band rejection.
const KAISER_BETA: f64 = 7.857;
/// Filter phases kept for a rate pair that has no small common ratio with 48 kHz (no real
/// device; the output position is then rounded down to 1/2048 of an input sample, which
/// leaves spurious tones around -75 dB).
const MAX_PHASES: u64 = 2048;
/// Upper bound for half the filter length. A 768 kHz device needs 418; this only keeps a
/// nonsensical rate reported by a driver from asking for gigabytes of coefficients.
const MAX_HALF_TAPS: usize = 1024;

/// The low-pass filter of the sample-rate conversion (a windowed sinc), as one set of
/// coefficients for each position an output sample can have between two input samples.
struct SincKernel {
    /// Input samples under the filter; half of them before the output position.
    taps: usize,
    phases: u64,
    /// `phases * taps`; each phase sums to 1.
    coeffs: Vec<f32>,
}

impl SincKernel {
    fn new(src_rate: u32, dst_rate: u32) -> Self {
        let (src, dst) = (src_rate.max(1) as u64, dst_rate.max(1) as u64);
        // Cut-off relative to the input Nyquist rate. When the rate goes down this is where
        // everything the output cannot hold is removed: it used to fold back into the
        // audible range.
        let cutoff = (dst as f64 / src as f64).min(1.0) * CUTOFF_SHARE;
        let half = ((SINC_ZERO_CROSSINGS / cutoff).ceil() as usize).clamp(1, MAX_HALF_TAPS);
        let taps = half * 2;
        let phases = (dst / gcd(src, dst)).min(MAX_PHASES);
        let i0_beta = bessel_i0(KAISER_BETA);
        let mut coeffs = Vec::with_capacity(phases as usize * taps);
        for phase in 0..phases {
            let frac = phase as f64 / phases as f64;
            let row_start = coeffs.len();
            let mut sum = 0.0f64;
            for k in 0..taps {
                // Distance from the output position to input sample `k` of the window.
                let d = frac + (half as f64 - 1.0) - k as f64;
                let x = d / half as f64;
                let c = if x.abs() >= 1.0 {
                    0.0
                } else {
                    let window = bessel_i0(KAISER_BETA * (1.0 - x * x).sqrt()) / i0_beta;
                    cutoff * sinc(cutoff * d) * window
                };
                sum += c;
                coeffs.push(c as f32);
            }
            // Exactly unity gain at every phase, so a steady level stays steady.
            for c in &mut coeffs[row_start..] {
                *c = (*c as f64 / sum) as f32;
            }
        }
        Self { taps, phases, coeffs }
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.max(1)
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

/// Modified Bessel function of the first kind, order 0 (for the Kaiser window).
fn bessel_i0(x: f64) -> f64 {
    let q = x * x / 4.0;
    let (mut sum, mut term) = (1.0f64, 1.0f64);
    for k in 1..200 {
        term *= q / (k * k) as f64;
        sum += term;
        if term < sum * 1e-15 {
            break;
        }
    }
    sum
}

/// Downmixes Mono/Stereo/Quad/5.1/7.1 (ITU-R BS.775 with headroom normalization) and resamples
/// to uniform 48 kHz Stereo `i16` required by Windows Media Foundation's hardware-friendly AAC-LC
/// encoder, while also computing peak RMS dB for optional auto-highlight spike detection.
///
/// The rate conversion is band-limited (a windowed-sinc filter). It used to interpolate
/// linearly between neighbouring samples: from a 44.1 kHz device that lost about 3 dB at
/// 15 kHz and left a mirror image of every tone in the audible range (a 10 kHz tone came
/// with a 13.9 kHz one at -23 dB), and from a 96 or 192 kHz device everything above 24 kHz
/// was folded back into the audible range unfiltered. Now that is removed: fully (80 dB)
/// from about 24.5 kHz, and what is left between 24 and 24.5 kHz lands above 23.5 kHz.
///
/// The filter needs the input on both sides of an output sample, so the output is late by
/// half the filter: [`AudioResampler::latency_secs`], about 0.6 ms from a 44.1 kHz device
/// or faster, up to 3.4 ms from an 8 kHz one. A device that already runs at 48 kHz is not
/// filtered and has no latency.
///
/// A band-limited signal can peak between its samples, so input that sits at full scale
/// (a clipped or hard-limited mix) can come out up to about 2 dB above it and is clipped
/// at full scale here. Linear interpolation could not overshoot.
pub struct AudioResampler {
    src: ChannelFormat,
    dst_rate: u32,
    stereo_scratch: Vec<[f32; 2]>,
    /// `None` when the rates are equal.
    kernel: Option<SincKernel>,
    /// Input not yet fully used: the samples under the filter for the next output sample
    /// start at `window_start`. Begins with silence in place of what came before the stream.
    pending: Vec<[f32; 2]>,
    window_start: usize,
    /// Position of the next output sample between two input samples, in units of
    /// `1 / dst_rate` input samples. Whole numbers, so it never drifts.
    pos_num: u64,
}

impl AudioResampler {
    pub fn new(src: ChannelFormat, dst_rate: u32) -> Self {
        let kernel = (src.sample_rate != dst_rate).then(|| SincKernel::new(src.sample_rate, dst_rate));
        let pending = match &kernel {
            Some(k) => vec![[0.0, 0.0]; k.taps - 1],
            None => Vec::new(),
        };
        Self {
            src,
            dst_rate,
            stereo_scratch: Vec::with_capacity(2048),
            kernel,
            pending,
            window_start: 0,
            pos_num: 0,
        }
    }

    /// How much later a sound leaves the converter than it went in.
    pub fn latency_secs(&self) -> f64 {
        match &self.kernel {
            Some(k) => (k.taps / 2) as f64 / self.src.sample_rate.max(1) as f64,
            None => 0.0,
        }
    }

    /// What `frame_count` frames of silence from the device become (`out_i16` is cleared
    /// first). Goes through the same conversion as real input, so the number of output
    /// frames stays exact and the sound before the silence does not linger in the filter.
    pub fn process_silence_into(&mut self, frame_count: usize, out_i16: &mut Vec<i16>) {
        out_i16.clear();
        if self.kernel.is_none() {
            out_i16.resize(frame_count * 2, 0);
            return;
        }
        self.pending
            .resize(self.pending.len() + frame_count, [0.0, 0.0]);
        self.resample_pending(out_i16);
    }

    /// Appends every output sample the pending input is complete for.
    fn resample_pending(&mut self, out_i16: &mut Vec<i16>) {
        let Some(kernel) = &self.kernel else {
            return;
        };
        let (src, dst) = (self.src.sample_rate.max(1) as u64, self.dst_rate.max(1) as u64);
        let taps = kernel.taps;
        let available = self.pending.len();
        out_i16.reserve((available as u64 * dst / src) as usize * 2 + 4);
        while self.window_start + taps <= available {
            let phase = (self.pos_num * kernel.phases / dst) as usize;
            let coeffs = &kernel.coeffs[phase * taps..(phase + 1) * taps];
            let window = &self.pending[self.window_start..self.window_start + taps];
            let (mut l, mut r) = (0.0f32, 0.0f32);
            for (sample, &c) in window.iter().zip(coeffs) {
                l += sample[0] * c;
                r += sample[1] * c;
            }
            // A band-limited signal can peak between its samples: clamp.
            out_i16.push((l.clamp(-1.0, 1.0) * 32767.0).round() as i16);
            out_i16.push((r.clamp(-1.0, 1.0) * 32767.0).round() as i16);
            self.pos_num += src;
            self.window_start += (self.pos_num / dst) as usize;
            self.pos_num %= dst;
        }
        let used = self.window_start.min(available);
        self.pending.drain(..used);
        self.window_start -= used;
    }

    /// Converts raw WASAPI frame bytes into interleaved 48 kHz Stereo `i16` samples and returns
    /// `(pcm_i16_interleaved, rms_db)`.
    pub fn process(&mut self, raw_bytes: &[u8], frame_count: usize) -> (Vec<i16>, f32) {
        let mut out = Vec::new();
        let rms_db = self.process_into(raw_bytes, frame_count, &mut out);
        (out, rms_db)
    }

    /// Zero-allocation variant of [`AudioResampler::process`] that writes into `out_i16` (clearing
    /// it first) and returns `rms_db`.
    pub fn process_into(
        &mut self,
        raw_bytes: &[u8],
        frame_count: usize,
        out_i16: &mut Vec<i16>,
    ) -> f32 {
        out_i16.clear();
        self.stereo_scratch.clear();
        self.stereo_scratch.reserve(frame_count);

        let ch = self.src.channels.max(1) as usize;
        let bytes_per_sample = (self.src.bits_per_sample / 8).max(1) as usize;
        let frame_stride = ch * bytes_per_sample;

        let mut energy_sum = 0.0_f64;

        // Headroom normalization factors so worst-case coherent ITU-R BS.775 downmix sums <= 1.0
        const SQRT1_2: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const GAIN_QUAD: f32 = 1.0 / (1.0 + SQRT1_2);
        const GAIN_5_1: f32 = 1.0 / (1.0 + 2.0 * SQRT1_2);
        const GAIN_7_1: f32 = 1.0 / (1.0 + 3.0 * SQRT1_2);

        for f in 0..frame_count {
            let base = f * frame_stride;
            if base + frame_stride > raw_bytes.len() {
                break;
            }
            let read_ch = |c: usize| -> f32 {
                let off = base + c * bytes_per_sample;
                match (self.src.is_float, bytes_per_sample) {
                    (true, 4) => {
                        let v = f32::from_le_bytes([
                            raw_bytes[off],
                            raw_bytes[off + 1],
                            raw_bytes[off + 2],
                            raw_bytes[off + 3],
                        ]);
                        if v.is_finite() { v } else { 0.0 }
                    }
                    (_, 1) => {
                        // Standard Windows PCM 8-bit is unsigned [0..255] centered at 128
                        (raw_bytes[off] as f32 - 128.0) / 128.0
                    }
                    (_, 2) => {
                        i16::from_le_bytes([raw_bytes[off], raw_bytes[off + 1]]) as f32 / 32768.0
                    }
                    (_, 3) => {
                        let s = ((raw_bytes[off] as i32)
                            | ((raw_bytes[off + 1] as i32) << 8)
                            | ((raw_bytes[off + 2] as i32) << 16))
                            << 8
                            >> 8;
                        s as f32 / 8_388_608.0
                    }
                    (_, 4) => {
                        i32::from_le_bytes([
                            raw_bytes[off],
                            raw_bytes[off + 1],
                            raw_bytes[off + 2],
                            raw_bytes[off + 3],
                        ]) as f32
                            / 2_147_483_648.0
                    }
                    _ => 0.0,
                }
            };

            let (l, r) = match ch {
                1 => {
                    let m = read_ch(0);
                    (m, m)
                }
                2 => (read_ch(0), read_ch(1)),
                4 => {
                    let fl = read_ch(0);
                    let fr = read_ch(1);
                    let bl = read_ch(2);
                    let br = read_ch(3);
                    (
                        ((fl + SQRT1_2 * bl) * GAIN_QUAD).clamp(-1.0, 1.0),
                        ((fr + SQRT1_2 * br) * GAIN_QUAD).clamp(-1.0, 1.0),
                    )
                }
                // ITU-R BS.775 5.1 surround -> Stereo downmix with headroom normalization
                6 => {
                    let fl = read_ch(0);
                    let fr = read_ch(1);
                    let c = read_ch(2);
                    let sl = read_ch(4);
                    let sr = read_ch(5);
                    (
                        ((fl + SQRT1_2 * c + SQRT1_2 * sl) * GAIN_5_1).clamp(-1.0, 1.0),
                        ((fr + SQRT1_2 * c + SQRT1_2 * sr) * GAIN_5_1).clamp(-1.0, 1.0),
                    )
                }
                // ITU-R BS.775 7.1 surround -> Stereo downmix with headroom normalization
                8 => {
                    let fl = read_ch(0);
                    let fr = read_ch(1);
                    let c = read_ch(2);
                    let bl = read_ch(4);
                    let br = read_ch(5);
                    let sl = read_ch(6);
                    let sr = read_ch(7);
                    (
                        ((fl + SQRT1_2 * c + SQRT1_2 * bl + SQRT1_2 * sl) * GAIN_7_1)
                            .clamp(-1.0, 1.0),
                        ((fr + SQRT1_2 * c + SQRT1_2 * br + SQRT1_2 * sr) * GAIN_7_1)
                            .clamp(-1.0, 1.0),
                    )
                }
                _ => (read_ch(0), read_ch(1)),
            };

            energy_sum += (l as f64 * l as f64 + r as f64 * r as f64) * 0.5;
            self.stereo_scratch.push([l, r]);
        }

        if self.stereo_scratch.is_empty() {
            return -96.0;
        }

        let rms = (energy_sum / self.stereo_scratch.len() as f64).sqrt() as f32;
        let rms_db = if rms > 1e-6 {
            20.0 * rms.log10()
        } else {
            -96.0
        };

        // Fast path when already at target sample rate
        if self.kernel.is_none() {
            out_i16.reserve(self.stereo_scratch.len() * 2);
            for [l, r] in &self.stereo_scratch {
                out_i16.push((l.clamp(-1.0, 1.0) * 32767.0).round() as i16);
                out_i16.push((r.clamp(-1.0, 1.0) * 32767.0).round() as i16);
            }
            return rms_db;
        }

        self.pending.extend_from_slice(&self.stereo_scratch);
        self.resample_pending(out_i16);

        rms_db
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_44100_mono_to_48000_stereo() {
        let mut r = AudioResampler::new(
            ChannelFormat {
                sample_rate: 44100,
                channels: 1,
                is_float: true,
                bits_per_sample: 32,
            },
            48000,
        );
        let samples = vec![0.5f32; 441];
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let (out, db) = r.process(&bytes, 441);
        // 441 @ 44.1kHz = 10ms -> 480 stereo frames = 960 i16 samples
        assert_eq!(out.len(), 960);
        assert!((db - (-6.02)).abs() < 0.2, "got {db} dB");
    }

    #[test]
    fn converts_8_16_24_32_pcm_and_float() {
        // 8-bit unsigned PCM: 128 = 0.0, 255 ≈ +0.992, 0 = -1.0
        let mut r8 = AudioResampler::new(
            ChannelFormat {
                sample_rate: 48000,
                channels: 1,
                is_float: false,
                bits_per_sample: 8,
            },
            48000,
        );
        let (out8, _) = r8.process(&[128, 255, 0], 3);
        assert_eq!(out8[0], 0);
        assert_eq!(out8[1], 0);
        assert!(out8[2] > 32000);
        assert_eq!(out8[4], -32767);

        // 16-bit signed PCM
        let mut r16 = AudioResampler::new(
            ChannelFormat {
                sample_rate: 48000,
                channels: 1,
                is_float: false,
                bits_per_sample: 16,
            },
            48000,
        );
        let raw16: Vec<u8> = [16384i16, -16384i16]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let (out16, _) = r16.process(&raw16, 2);
        assert!((out16[0] - 16384).abs() <= 1);
        assert!((out16[2] + 16384).abs() <= 1);

        // 24-bit signed PCM (+0.5 = 4_194_304, -0.5 = -4_194_304)
        let mut r24 = AudioResampler::new(
            ChannelFormat {
                sample_rate: 48000,
                channels: 1,
                is_float: false,
                bits_per_sample: 24,
            },
            48000,
        );
        let pos24 = 4_194_304i32.to_le_bytes();
        let neg24 = (-4_194_304i32).to_le_bytes();
        let raw24 = [pos24[0], pos24[1], pos24[2], neg24[0], neg24[1], neg24[2]];
        let (out24, _) = r24.process(&raw24, 2);
        assert!((out24[0] - 16384).abs() <= 2);
        assert!((out24[2] + 16384).abs() <= 2);

        // 32-bit signed integer PCM (+0.5 = 1_073_741_824, -0.5 = -1_073_741_824)
        let mut r32 = AudioResampler::new(
            ChannelFormat {
                sample_rate: 48000,
                channels: 1,
                is_float: false,
                bits_per_sample: 32,
            },
            48000,
        );
        let raw32: Vec<u8> = [1_073_741_824i32, -1_073_741_824i32]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let (out32, _) = r32.process(&raw32, 2);
        assert!((out32[0] - 16384).abs() <= 1);
        assert!((out32[2] + 16384).abs() <= 1);

        // 32-bit float (including NaN sanitization)
        let mut rf = AudioResampler::new(
            ChannelFormat {
                sample_rate: 48000,
                channels: 1,
                is_float: true,
                bits_per_sample: 32,
            },
            48000,
        );
        let rawf: Vec<u8> = [0.5f32, f32::NAN]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let (outf, _) = rf.process(&rawf, 2);
        assert!((outf[0] - 16384).abs() <= 1);
        assert_eq!(outf[2], 0);
    }

    #[test]
    fn downmixes_5_1_and_7_1_without_clipping() {
        // 5.1 full-scale coherent signal across FL, FR, C, LFE, SL, SR
        let mut r51 = AudioResampler::new(
            ChannelFormat {
                sample_rate: 48000,
                channels: 6,
                is_float: true,
                bits_per_sample: 32,
            },
            48000,
        );
        // Frame 0: full scale (+1.0), Frame 1: only FL = +1.0 (rest 0) -> must preserve distinction (no flat-top clip!)
        let frame_all_ones = [1.0f32, 1.0, 1.0, 1.0, 1.0, 1.0];
        let frame_only_fl = [1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0];
        let raw51: Vec<u8> = frame_all_ones
            .iter()
            .chain(frame_only_fl.iter())
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let (out51, _) = r51.process(&raw51, 2);
        // Must not saturate at 32767 for only FL vs all-ones: all_ones should be ~32767 and > only_fl
        assert!(out51[0] >= 32700, "got {}", out51[0]);
        assert!(
            (out51[0] as i32) > (out51[2] as i32) * 2,
            "clipped! all={}, fl={}",
            out51[0],
            out51[2]
        );

        // 7.1 full-scale coherent signal across FL, FR, C, LFE, BL, BR, SL, SR
        let mut r71 = AudioResampler::new(
            ChannelFormat {
                sample_rate: 48000,
                channels: 8,
                is_float: true,
                bits_per_sample: 32,
            },
            48000,
        );
        let f71_all = [1.0f32; 8];
        let f71_half = [0.5f32; 8];
        let raw71: Vec<u8> = f71_all
            .iter()
            .chain(f71_half.iter())
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let (out71, _) = r71.process(&raw71, 2);
        assert!(out71[0] >= 32700, "got {}", out71[0]);
        assert!(
            ((out71[0] as i32) - (out71[2] as i32) * 2).abs() <= 2,
            "non-linear clip: {} vs {}",
            out71[0],
            out71[2]
        );
    }

    #[test]
    fn the_result_does_not_depend_on_how_the_input_is_cut_into_packets() {
        // Resample a linear ramp from 44100 Hz -> 48000 Hz in small chunks vs one single call.
        let total_frames = 882; // 20 ms
        let ramp: Vec<f32> = (0..total_frames)
            .map(|i| -0.8 + 1.6 * (i as f32 / (total_frames - 1) as f32))
            .collect();
        let all_bytes: Vec<u8> = ramp.iter().flat_map(|s| s.to_le_bytes()).collect();

        let fmt = ChannelFormat {
            sample_rate: 44100,
            channels: 1,
            is_float: true,
            bits_per_sample: 32,
        };

        let mut single = AudioResampler::new(fmt, 48000);
        let (expected, _) = single.process(&all_bytes, total_frames);
        assert_eq!(expected.len(), 960 * 2);

        let mut chunked = AudioResampler::new(fmt, 48000);
        let mut actual = Vec::new();
        for chunk in ramp.chunks(147) {
            let b: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
            let (out, _) = chunked.process(&b, chunk.len());
            actual.extend_from_slice(&out);
        }

        assert_eq!(actual, expected);
    }

    fn mono_float(sample_rate: u32) -> ChannelFormat {
        ChannelFormat {
            sample_rate,
            channels: 1,
            is_float: true,
            bits_per_sample: 32,
        }
    }

    /// Two seconds of a sine at `freq_hz` and half of full scale, converted to 48 kHz in
    /// packets of 10 ms as the device delivers them. Left channel, full scale = 1.
    fn converted_tone(src_rate: u32, freq_hz: f64) -> Vec<f64> {
        let mut r = AudioResampler::new(mono_float(src_rate), 48_000);
        let input: Vec<f32> = (0..src_rate as usize * 2)
            .map(|n| (0.5 * (std::f64::consts::TAU * freq_hz * n as f64 / src_rate as f64).sin()) as f32)
            .collect();
        let mut out = Vec::new();
        for packet in input.chunks(src_rate as usize / 100) {
            let bytes: Vec<u8> = packet.iter().flat_map(|s| s.to_le_bytes()).collect();
            let (pcm, _) = r.process(&bytes, packet.len());
            out.extend(pcm.chunks_exact(2).map(|c| c[0] as f64 / 32767.0));
        }
        out
    }

    /// Level of the `freq_hz` component of `signal` (48 kHz) in dB relative to a sine of
    /// half of full scale. The first tenth of a second is left out.
    fn level_db(signal: &[f64], freq_hz: f64) -> f64 {
        let body = &signal[4_800..];
        let (mut re, mut im, mut weight) = (0.0f64, 0.0f64, 0.0f64);
        for (n, x) in body.iter().enumerate() {
            let hann = 0.5 - 0.5 * (std::f64::consts::TAU * n as f64 / (body.len() - 1) as f64).cos();
            let angle = std::f64::consts::TAU * freq_hz * n as f64 / 48_000.0;
            re += hann * x * angle.cos();
            im += hann * x * angle.sin();
            weight += hann;
        }
        let amplitude = 2.0 * (re * re + im * im).sqrt() / weight;
        20.0 * (amplitude.max(1e-12) / 0.5).log10()
    }

    #[test]
    fn a_44100_hz_device_is_converted_without_a_mirror_tone_or_treble_loss() {
        // Linear interpolation measured -23 dB at the mirror frequency, -1.5 dB at 10 kHz
        // and -3.4 dB at 15 kHz with these signals.
        let tone = converted_tone(44_100, 10_000.0);
        assert!(level_db(&tone, 10_000.0).abs() < 0.05, "{}", level_db(&tone, 10_000.0));
        let mirror = 48_000.0 - (44_100.0 - 10_000.0);
        assert!(level_db(&tone, mirror) < -70.0, "mirror at {} dB", level_db(&tone, mirror));

        let treble = converted_tone(44_100, 15_000.0);
        assert!(level_db(&treble, 15_000.0).abs() < 0.05, "{}", level_db(&treble, 15_000.0));
        let low = converted_tone(44_100, 100.0);
        assert!(level_db(&low, 100.0).abs() < 0.05, "{}", level_db(&low, 100.0));
    }

    #[test]
    fn ultrasonic_sound_from_a_96_or_192_khz_device_is_removed_not_folded_back() {
        // 30 kHz at 96 kHz would land on 18 kHz; 40 kHz at 192 kHz on 8 kHz. Without a
        // filter both arrived at full level (measured: 0.0 dB).
        let ultrasonic = converted_tone(96_000, 30_000.0);
        assert!(level_db(&ultrasonic, 18_000.0) < -70.0, "{}", level_db(&ultrasonic, 18_000.0));
        let ultrasonic = converted_tone(192_000, 40_000.0);
        assert!(level_db(&ultrasonic, 8_000.0) < -70.0, "{}", level_db(&ultrasonic, 8_000.0));

        // What can be heard passes unchanged.
        for (rate, freq) in [(96_000, 1_000.0), (96_000, 15_000.0), (192_000, 15_000.0)] {
            let tone = converted_tone(rate, freq);
            assert!(level_db(&tone, freq).abs() < 0.05, "{rate} Hz, {freq} Hz: {}", level_db(&tone, freq));
        }
    }

    #[test]
    fn a_low_rate_microphone_is_converted_without_mirror_tones() {
        // A 16 kHz headset microphone: a 3 kHz voice component has its mirror at 13 kHz
        // (linear interpolation: -24 dB).
        let tone = converted_tone(16_000, 3_000.0);
        assert!(level_db(&tone, 3_000.0).abs() < 0.05, "{}", level_db(&tone, 3_000.0));
        assert!(level_db(&tone, 13_000.0) < -70.0, "{}", level_db(&tone, 13_000.0));
    }

    #[test]
    fn the_number_of_output_frames_is_exact_for_any_packet_size() {
        for (rate, packet) in [(44_100u32, 441usize), (44_100, 448), (96_000, 960), (22_050, 37), (16_000, 160), (47_999, 480)] {
            let mut r = AudioResampler::new(mono_float(rate), 48_000);
            let silence = vec![0u8; packet * 4];
            let mut frames_in = 0usize;
            let mut frames_out = 0usize;
            let mut scratch = Vec::new();
            while frames_in < rate as usize * 3 {
                // Real packets and packets the device flags as silent, mixed.
                if (frames_in / packet) % 3 == 0 {
                    r.process_silence_into(packet, &mut scratch);
                } else {
                    r.process_into(&silence, packet, &mut scratch);
                }
                frames_in += packet;
                frames_out += scratch.len() / 2;
                // Never more than one frame away from the exact ratio, at any moment.
                let exact = frames_in as f64 * 48_000.0 / rate as f64;
                assert!((frames_out as f64 - exact).abs() <= 1.0, "{rate} Hz: {frames_out} for {exact}");
            }
        }
    }

    #[test]
    fn a_steady_level_stays_steady_and_a_click_arrives_after_the_stated_latency() {
        let mut r = AudioResampler::new(mono_float(44_100), 48_000);
        let bytes: Vec<u8> = std::iter::repeat(0.5f32).take(4_410).flat_map(|s| s.to_le_bytes()).collect();
        let (out, _) = r.process(&bytes, 4_410);
        // After the filter has filled, every phase gives the same level.
        assert!(out[400..].iter().all(|&v| (v as i32 - 16_384).abs() <= 1), "{:?}", &out[400..420]);

        // A single click at input sample 1000 comes out centred on output sample
        // (1000 / 44100 + latency) * 48000.
        let mut r = AudioResampler::new(mono_float(44_100), 48_000);
        let mut click = vec![0.0f32; 4_410];
        click[1_000] = 0.9;
        let bytes: Vec<u8> = click.iter().flat_map(|s| s.to_le_bytes()).collect();
        let (out, _) = r.process(&bytes, 4_410);
        let peak_at = out.chunks_exact(2).enumerate().max_by_key(|(_, c)| c[0].abs()).unwrap().0;
        let expected = (1_000.0 / 44_100.0 + r.latency_secs()) * 48_000.0;
        assert!((peak_at as f64 - expected).abs() <= 1.0, "peak at {peak_at}, expected {expected}");
        assert!(r.latency_secs() > 0.0 && r.latency_secs() < 0.001, "{}", r.latency_secs());
        assert_eq!(AudioResampler::new(mono_float(48_000), 48_000).latency_secs(), 0.0);
    }

    #[test]
    fn the_edge_of_the_pass_band_is_where_the_comments_say() {
        // 44.1 kHz in: flat to about 18 kHz, half level (-6 dB) at 0.92 of 22.05 kHz.
        let level_at = |rate: u32, freq: f64| level_db(&converted_tone(rate, freq), freq);
        assert!(level_at(44_100, 18_000.0).abs() < 0.05, "{}", level_at(44_100, 18_000.0));
        assert!((level_at(44_100, 20_286.0) + 6.0).abs() < 0.5, "{}", level_at(44_100, 20_286.0));
        // 96 kHz in: 24.5 kHz would land on 23.5 kHz and is 80 dB down.
        let folded = level_db(&converted_tone(96_000, 24_500.0), 23_500.0);
        assert!(folded < -75.0, "{folded}");
        assert!(level_at(96_000, 20_000.0).abs() < 0.05, "{}", level_at(96_000, 20_000.0));
    }

    #[test]
    fn a_full_scale_signal_is_clipped_at_full_scale_not_wrapped() {
        // A square wave at full scale overshoots between its samples once it is
        // band-limited. The output must stop at full scale on both sides.
        let mut r = AudioResampler::new(mono_float(44_100), 48_000);
        let square: Vec<u8> = (0..4_410)
            .map(|n| if (n / 22) % 2 == 0 { 1.0f32 } else { -1.0 })
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let (out, _) = r.process(&square, 4_410);
        assert!(out.iter().any(|&v| v == 32_767) && out.iter().any(|&v| v == -32_767));
        // A sine at full scale is not touched.
        let tone = converted_tone(44_100, 1_000.0);
        assert!(tone.iter().all(|v| v.abs() <= 0.5001));
    }

    #[test]
    fn a_nonsensical_device_rate_does_not_ask_for_gigabytes() {
        let r = AudioResampler::new(mono_float(u32::MAX), 48_000);
        let kernel = r.kernel.as_ref().unwrap();
        assert!(kernel.coeffs.len() <= 2 * MAX_HALF_TAPS * MAX_PHASES as usize);
        // The fastest real device keeps its full filter.
        let r = AudioResampler::new(mono_float(768_000), 48_000);
        assert!(r.kernel.as_ref().unwrap().taps / 2 < MAX_HALF_TAPS);
    }

    #[test]
    fn sound_before_a_silent_packet_does_not_linger() {
        let mut r = AudioResampler::new(mono_float(44_100), 48_000);
        let loud: Vec<u8> = std::iter::repeat(0.8f32).take(441).flat_map(|s| s.to_le_bytes()).collect();
        let (_, _) = r.process(&loud, 441);
        let mut out = Vec::new();
        // The device reports silence without data. The tail of the loud packet is still
        // under the filter and comes out first; after that, nothing.
        r.process_silence_into(441, &mut out);
        assert_eq!(out.len(), 960);
        assert!(out[..40].iter().any(|&v| v != 0), "the tail of the sound was lost");
        assert!(out[200..].iter().all(|&v| v == 0), "sound lingered: {:?}", &out[200..220]);
        r.process_silence_into(441, &mut out);
        assert!(out.iter().all(|&v| v == 0));

        // At 48 kHz nothing is filtered: silence is just silence.
        let mut r = AudioResampler::new(mono_float(48_000), 48_000);
        r.process_silence_into(480, &mut out);
        assert_eq!(out, vec![0i16; 960]);
    }
}
