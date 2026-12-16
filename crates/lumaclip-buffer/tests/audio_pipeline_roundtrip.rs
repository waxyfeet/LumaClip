use lumaclip_audio::MfAacEncoder;
use lumaclip_buffer::{mux_gops_to_mp4, GopChunk, StoredAudioPacket, StoredVideoPacket};
use lumaclip_core::{ColorSpaceEpoch, HdrLightStats, VideoCodec};
use lumaclip_export::ffmpeg::resolve_ffprobe_binary;
use lumaclip_export::resolve_ffmpeg_binary;
use std::f64::consts::TAU;
use std::path::PathBuf;
use std::process::Command;

struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits_in_cur: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            cur: 0,
            bits_in_cur: 0,
        }
    }

    fn push_bits(&mut self, val: u64, n: u8) {
        for i in (0..n).rev() {
            self.cur = (self.cur << 1) | (((val >> i) & 1) as u8);
            self.bits_in_cur += 1;
            if self.bits_in_cur == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.bits_in_cur = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits_in_cur > 0 {
            self.cur <<= 8 - self.bits_in_cur;
            self.bytes.push(self.cur);
        }
        self.bytes
    }
}

fn make_synthetic_av1_seq_obu_1080p60() -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.push_bits(0, 3); // seq_profile = 0 (Main)
    bw.push_bits(0, 1); // still_picture
    bw.push_bits(0, 1); // reduced_still_picture_header
    bw.push_bits(0, 1); // timing_info_present_flag
    bw.push_bits(0, 1); // initial_display_delay_present_flag
    bw.push_bits(0, 5); // operating_points_cnt_minus_1 = 0
    bw.push_bits(0, 12); // operating_point_idc
    bw.push_bits(9, 5); // level 4.1
    bw.push_bits(0, 1); // tier 0
    bw.push_bits(11, 4); // frame_width_bits_minus_1 (12 bits)
    bw.push_bits(11, 4); // frame_height_bits_minus_1 (12 bits)
    bw.push_bits(1919, 12);
    bw.push_bits(1079, 12);
    bw.push_bits(0, 1); // frame_id_numbers_present_flag
    bw.push_bits(0, 3);
    bw.push_bits(0, 4);
    bw.push_bits(0, 1);
    bw.push_bits(1, 1);
    bw.push_bits(1, 1);
    bw.push_bits(0, 3);
    bw.push_bits(0, 1); // high_bitdepth = 0 (8-bit)
    bw.push_bits(0, 1); // mono_chrome = 0
    bw.push_bits(0, 1); // color_description_present_flag = 0
    bw.push_bits(0, 1); // color_range = 0 (TV)
    bw.push_bits(1, 2); // chroma_sample_position = 1 (left)
    bw.push_bits(1, 1); // trailing bit
    let payload = bw.finish();

    let mut out = vec![0x0A, payload.len() as u8];
    out.extend_from_slice(&payload);
    out
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn parse_volumedetect_db(stderr: &str, key: &str) -> Option<f64> {
    for line in stderr.lines() {
        if let Some(pos) = line.find(key) {
            let rest = line[pos + key.len()..].trim();
            let val_str = rest.split_whitespace().next()?;
            if let Ok(v) = val_str.parse::<f64>() {
                return Some(v);
            }
        }
    }
    None
}

#[test]
fn mf_aac_sine_wave_roundtrips_through_mp4_muxer_with_expected_volume() {
    const SAMPLE_RATE: usize = 48_000;
    const DURATION_SECS: f64 = 1.5;
    const FREQ_HZ: f64 = 440.0;
    // -6 dBFS amplitude
    let amplitude = 10.0_f64.powf(-6.0 / 20.0) * 32767.0;
    let total_frames = (SAMPLE_RATE as f64 * DURATION_SECS).round() as usize;

    let mut pcm_interleaved = Vec::with_capacity(total_frames * 2);
    for n in 0..total_frames {
        let sample = (amplitude * (TAU * FREQ_HZ * n as f64 / SAMPLE_RATE as f64).sin())
            .round()
            .clamp(-32768.0, 32767.0) as i16;
        pcm_interleaved.push(sample);
        pcm_interleaved.push(sample);
    }

    let mut encoder = MfAacEncoder::new(192).expect("MfAacEncoder::new(192) should succeed");
    let mut raw_aac_frames = Vec::new();
    for chunk in pcm_interleaved.chunks(1024 * 2) {
        let pkts = encoder.encode(chunk).expect("encode PCM chunk");
        raw_aac_frames.extend(pkts);
    }
    raw_aac_frames.extend(encoder.flush().expect("flush trailing AAC frames"));
    assert!(
        raw_aac_frames.len() >= 68,
        "expected ~70 AAC frames for 1.5s @ 48kHz, got {}",
        raw_aac_frames.len()
    );

    let mut stored_audio = Vec::with_capacity(raw_aac_frames.len());
    for (idx, data) in raw_aac_frames.into_iter().enumerate() {
        let cur_samples = idx as i128 * 1024;
        let next_samples = (idx + 1) as i128 * 1024;
        let pts_us = ((cur_samples * 1_000_000) / SAMPLE_RATE as i128) as i64;
        let next_pts_us = ((next_samples * 1_000_000) / SAMPLE_RATE as i128) as i64;
        stored_audio.push(StoredAudioPacket {
            track_index: 0,
            track_name: "Game".to_string(),
            data,
            pts_us,
            duration_us: next_pts_us - pts_us,
        });
    }

    let seq_hdr = make_synthetic_av1_seq_obu_1080p60();
    let make_video_packets = |start_frame: usize, end_frame: usize| -> Vec<StoredVideoPacket> {
        (start_frame..end_frame)
            .map(|f| {
                let pts_us = ((f as i128 * 1_000_000) / 60) as i64;
                let next_pts_us = (((f + 1) as i128 * 1_000_000) / 60) as i64;
                StoredVideoPacket {
                    data: vec![0x32, 0x01, (f & 0xFF) as u8],
                    pts_us,
                    duration_us: next_pts_us - pts_us,
                    is_keyframe: f == start_frame,
                }
            })
            .collect()
    };

    let (gop0_audio, gop1_audio): (Vec<_>, Vec<_>) = stored_audio
        .into_iter()
        .partition(|pkt| pkt.pts_us < 1_000_000);

    let gops = vec![
        GopChunk {
            gop_id: 0,
            start_pts_us: 0,
            end_pts_us: 1_000_000,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: VideoCodec::Av110Bit,
            color_epoch: ColorSpaceEpoch::SdrRec709,
            hdr_stats: HdrLightStats::default(),
            sequence_header: seq_hdr.clone(),
            video_packets: make_video_packets(0, 60),
            audio_packets: gop0_audio,
            markers: vec![],
        },
        GopChunk {
            gop_id: 1,
            start_pts_us: 1_000_000,
            end_pts_us: 1_500_000,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: VideoCodec::Av110Bit,
            color_epoch: ColorSpaceEpoch::SdrRec709,
            hdr_stats: HdrLightStats::default(),
            sequence_header: seq_hdr,
            video_packets: make_video_packets(60, 90),
            audio_packets: gop1_audio,
            markers: vec![],
        },
    ];

    let tmp_mp4 = std::env::temp_dir().join(format!(
        "lumaclip_audio_pipeline_roundtrip_{}.mp4",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp_mp4);
    let _cleanup = TempFileGuard(tmp_mp4.clone());

    let mux_res = mux_gops_to_mp4(&gops, &tmp_mp4).expect("mux_gops_to_mp4 should succeed");
    assert_eq!(mux_res.tracks.len(), 1);
    assert_eq!(mux_res.tracks[0].name, "Game");

    let ffmpeg = resolve_ffmpeg_binary(None).expect("resolve ffmpeg");
    let ffprobe = resolve_ffprobe_binary(&ffmpeg);

    let probe_out = Command::new(&ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=codec_name,sample_rate,channels",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(&tmp_mp4)
        .output()
        .expect("ffprobe should execute");
    assert!(
        probe_out.status.success(),
        "ffprobe failed: {}",
        String::from_utf8_lossy(&probe_out.stderr)
    );
    let probe_stdout = String::from_utf8_lossy(&probe_out.stdout);
    assert!(
        probe_stdout.contains("codec_name=aac"),
        "expected AAC stream, got:\n{probe_stdout}"
    );
    assert!(
        probe_stdout.contains("sample_rate=48000"),
        "expected 48000 Hz sample rate, got:\n{probe_stdout}"
    );
    assert!(
        probe_stdout.contains("channels=2"),
        "expected stereo (channels=2), got:\n{probe_stdout}"
    );

    let vol_out = Command::new(&ffmpeg)
        .args(["-hide_banner", "-i"])
        .arg(&tmp_mp4)
        .args(["-vn", "-af", "volumedetect", "-f", "null", "-"])
        .output()
        .expect("ffmpeg volumedetect should execute");
    assert!(
        vol_out.status.success(),
        "ffmpeg volumedetect failed: {}",
        String::from_utf8_lossy(&vol_out.stderr)
    );
    let vol_stderr = String::from_utf8_lossy(&vol_out.stderr);
    let mean_vol = parse_volumedetect_db(&vol_stderr, "mean_volume:")
        .unwrap_or_else(|| panic!("missing mean_volume in ffmpeg output:\n{vol_stderr}"));
    let max_vol = parse_volumedetect_db(&vol_stderr, "max_volume:")
        .unwrap_or_else(|| panic!("missing max_volume in ffmpeg output:\n{vol_stderr}"));
    eprintln!("MP4 volumedetect: mean_volume={mean_vol} dB, max_volume={max_vol} dB");

    assert!(
        (-20.0..=-3.0).contains(&mean_vol),
        "expected mean_volume in [-20.0, -3.0] dB, got {mean_vol} dB\n{vol_stderr}"
    );
    assert!(
        max_vol >= -10.0,
        "expected max_volume >= -10.0 dB, got {max_vol} dB\n{vol_stderr}"
    );
}
