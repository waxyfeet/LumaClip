/// Source PCM channel layout & sample format reported by WASAPI.
#[derive(Debug, Clone, Copy)]
pub struct ChannelFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub is_float: bool,
    pub bits_per_sample: u16,
}

/// Downmixes Mono/Stereo/Quad/5.1/7.1 (ITU-R BS.775 with headroom normalization) and resamples
/// to uniform 48 kHz Stereo `i16` required by Windows Media Foundation's hardware-friendly AAC-LC
/// encoder, while also computing peak RMS dB for optional auto-highlight spike detection.
pub struct AudioResampler {
    src: ChannelFormat,
    dst_rate: u32,
    frac_pos: f64,
    prev_sample: [f32; 2],
    stereo_scratch: Vec<[f32; 2]>,
}

impl AudioResampler {
    pub fn new(src: ChannelFormat, dst_rate: u32) -> Self {
        Self {
            src,
            dst_rate,
            frac_pos: 0.0,
            prev_sample: [0.0, 0.0],
            stereo_scratch: Vec::with_capacity(2048),
        }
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
        if self.src.sample_rate == self.dst_rate {
            out_i16.reserve(self.stereo_scratch.len() * 2);
            for [l, r] in &self.stereo_scratch {
                out_i16.push((l.clamp(-1.0, 1.0) * 32767.0).round() as i16);
                out_i16.push((r.clamp(-1.0, 1.0) * 32767.0).round() as i16);
            }
            if let Some(&last) = self.stereo_scratch.last() {
                self.prev_sample = last;
            }
            self.frac_pos = 0.0;
            return rms_db;
        }

        // Linear-interpolated resampler with exact fractional carry-over across chunk boundaries.
        // Stop before `in_len - 1` so we never hold/repeat the last sample when the next chunk
        // provides the true `s1 = next_chunk[0]` via `idx = -1 -> s0 = prev_sample, s1 = cur[0]`.
        let step = self.src.sample_rate.max(1) as f64 / self.dst_rate.max(1) as f64;
        let in_len = self.stereo_scratch.len();
        let est_out = ((in_len as f64) / step).ceil() as usize + 2;
        out_i16.reserve(est_out * 2);

        let limit = (in_len as f64) - 1.0;
        while self.frac_pos < limit {
            let idx = self.frac_pos.floor() as isize;
            let t = (self.frac_pos - idx as f64) as f32;
            let s0 = if idx < 0 {
                self.prev_sample
            } else {
                self.stereo_scratch[idx as usize]
            };
            let s1 = self.stereo_scratch[(idx + 1) as usize];
            let l = s0[0] + (s1[0] - s0[0]) * t;
            let r = s0[1] + (s1[1] - s0[1]) * t;
            out_i16.push((l.clamp(-1.0, 1.0) * 32767.0).round() as i16);
            out_i16.push((r.clamp(-1.0, 1.0) * 32767.0).round() as i16);
            self.frac_pos += step;
        }
        self.frac_pos -= in_len as f64;
        if let Some(&last) = self.stereo_scratch.last() {
            self.prev_sample = last;
        }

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
        // 441 @ 44.1kHz = 10ms -> ~480 stereo frames = ~960 i16 samples
        assert!((out.len() as i32 - 960).abs() <= 4, "got {} samples", out.len());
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
    fn fractional_carryover_preserves_boundary_continuity() {
        // Resample a linear ramp from 44100 Hz -> 48000 Hz in small chunks vs one single call.
        // Outputs must match sample-for-sample across chunk boundaries!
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

        let mut chunked = AudioResampler::new(fmt, 48000);
        let mut actual = Vec::new();
        for chunk in ramp.chunks(147) {
            let b: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
            let (out, _) = chunked.process(&b, chunk.len());
            actual.extend_from_slice(&out);
        }

        assert_eq!(actual.len(), expected.len(), "frame count mismatch across chunk boundary");
        for (idx, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
            assert!(
                (a - e).abs() <= 1,
                "discontinuity at output i16 index {idx}: chunked={a} vs single={e}"
            );
        }
    }
}
