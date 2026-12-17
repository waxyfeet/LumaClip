//! Is the audio the Media Foundation AAC encoder produces late against what it was fed?
//!
//! The recorder stamps the `k`-th frame the encoder emits as `k * 1024` samples after the
//! start, which is only right if the encoder adds no start-up delay of its own. Most AAC
//! encoders do (FFmpeg's: 1024 samples). This measures it: a noise burst is encoded, the
//! frames are decoded with FFmpeg, and the decoded burst is located against the original.
//!
//! Needs the Windows AAC encoder and an FFmpeg (the one the app would use); without them
//! it measures nothing and says so on standard error.
use lumaclip_audio::MfAacEncoder;
use lumaclip_export::resolve_ffmpeg_binary;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What the recorder can be set to, in kbit/s.
const BITRATES: [u32; 4] = [96, 128, 160, 192];
/// Where the noise burst starts and ends in the test signal, in samples.
const BURST_START: usize = 12_000;
const BURST_END: usize = 36_000;

/// Wraps one raw AAC-LC frame (48 kHz stereo) in an ADTS header. A plain ADTS stream has no
/// edit list or other hint that would let the decoder skip anything.
fn adts(frame: &[u8]) -> Vec<u8> {
    let len = frame.len() + 7;
    let mut out = vec![
        0xFF,
        0xF1,
        0x4C,
        0x80 | ((len >> 11) as u8 & 0x03),
        ((len >> 3) & 0xFF) as u8,
        (((len & 7) as u8) << 5) | 0x1F,
        0xFC,
    ];
    out.extend_from_slice(frame);
    out
}

fn decode_left_channel(ffmpeg: &Path, input: &Path, out: &Path) -> Vec<f64> {
    let ok = Command::new(ffmpeg)
        .args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(input)
        .args(["-f", "s16le", "-ac", "2", "-ar", "48000"])
        .arg(out)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "ffmpeg could not decode {}", input.display());
    std::fs::read(out)
        .unwrap()
        .chunks_exact(4)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f64)
        .collect()
}

/// By how many samples `decoded` is late against `reference` (where their correlation
/// peaks, looked for from 512 samples early to 2304 late), and how strong that peak is
/// (1 = identical). A tenth of a second of the burst is enough to place it.
fn delay_of(reference: &[f64], decoded: &[f64]) -> (i64, f64) {
    let burst = BURST_START..BURST_START + 4_800;
    let energy: f64 = reference[burst.clone()].iter().map(|v| v * v).sum();
    let mut best = (0i64, f64::MIN);
    for lag in -512i64..=2304 {
        let sum: f64 = burst
            .clone()
            .filter_map(|n| {
                let m = n as i64 + lag;
                (m >= 0 && (m as usize) < decoded.len()).then(|| reference[n] * decoded[m as usize])
            })
            .sum();
        if sum > best.1 {
            best = (lag, sum);
        }
    }
    (best.0, best.1 / energy)
}

#[test]
fn mf_aac_output_lines_up_with_its_input() {
    let ffmpeg: PathBuf = match resolve_ffmpeg_binary(None) {
        Ok(bin) if Command::new(&bin).arg("-version").output().is_ok_and(|o| o.status.success()) => bin,
        _ => {
            eprintln!("skipping: no ffmpeg found");
            return;
        }
    };
    let ffmpeg = ffmpeg.as_path();
    if let Err(e) = MfAacEncoder::new(192) {
        eprintln!("skipping: no Media Foundation AAC encoder here: {e:#}");
        return;
    }
    let dir = std::env::temp_dir().join(format!("lumaclip_aac_delay_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 0.25 s of silence, 0.5 s of smoothed noise, silence up to 48 whole frames.
    let total = 1024 * 48;
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut white = vec![0.0f64; total];
    for v in &mut white[BURST_START..BURST_END] {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        *v = ((seed >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0;
    }
    let pcm: Vec<i16> = (0..total)
        .flat_map(|n| {
            let smoothed = (n.saturating_sub(4)..=n).map(|i| white[i]).sum::<f64>() / 5.0;
            let v = (smoothed * 16_000.0).round() as i16;
            [v, v]
        })
        .collect();
    let reference: Vec<f64> = pcm.chunks_exact(2).map(|c| c[0] as f64).collect();

    // The method must be able to see a delay: FFmpeg's own encoder has one of 1024 samples.
    let raw_in = dir.join("in.raw");
    std::fs::write(&raw_in, pcm.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
    let known = dir.join("known.aac");
    let encoded = Command::new(ffmpeg)
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args(["-f", "s16le", "-ar", "48000", "-ac", "2", "-i"])
        .arg(&raw_in)
        .args(["-c:a", "aac", "-b:a", "192k"])
        .arg(&known)
        .status()
        .is_ok_and(|s| s.success());
    if !encoded {
        eprintln!("skipping: this ffmpeg cannot encode AAC");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let known_decoded = decode_left_channel(ffmpeg, &known, &dir.join("known.raw"));
    // 49 frames for 48 of input: the decoder hands out every frame, the delay included.
    assert_eq!(known_decoded.len(), 49 * 1024, "the decoder dropped or added samples");
    let (known_delay, known_match) = delay_of(&reference, &known_decoded);
    assert!(known_match > 0.8, "the burst was not found again (match {known_match:.2})");
    assert!((known_delay - 1024).abs() <= 2, "FFmpeg's AAC encoder measured {known_delay} samples late, expected 1024");

    // The recorder feeds whatever the device delivers: whole frames, 10 ms at 48 kHz,
    // 10 ms converted from 44.1 kHz.
    for (bitrate, packet_frames) in BITRATES.into_iter().flat_map(|b| [1024usize, 480, 441].map(|p| (b, p))) {
        let mut encoder = MfAacEncoder::new(bitrate).unwrap();
        let mut frames = Vec::new();
        for packet in pcm.chunks(packet_frames * 2) {
            frames.extend(encoder.encode(packet).unwrap());
        }
        // The recorder never flushes: the two newest frames stay in the encoder.
        assert_eq!(frames.len(), 46, "{bitrate} kbit/s: frames before the flush");
        frames.extend(encoder.flush().unwrap());
        assert_eq!(frames.len(), 48, "one frame out for each 1024 samples in");

        let aac = dir.join("mf.aac");
        std::fs::write(&aac, frames.iter().flat_map(|f| adts(f)).collect::<Vec<u8>>()).unwrap();
        let decoded = decode_left_channel(ffmpeg, &aac, &dir.join("mf.raw"));
        assert_eq!(decoded.len(), 48 * 1024, "the decoder dropped or added samples");
        let (delay, found) = delay_of(&reference, &decoded);
        assert!(found > 0.8, "the burst was not found again (match {found:.2})");
        assert!(
            delay.abs() <= 2,
            "the Media Foundation AAC encoder's output is {delay} samples late ({bitrate} kbit/s, \
             packets of {packet_frames} frames). The recorder's audio clock assumes 0: \
             AudioTimelineClock::next_emitted_frame_timing has to subtract this."
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
