use crate::pipeline::RecorderHandle;
use anyhow::{anyhow, Context, Result};
use lumaclip_core::{AppConfig, LumaClipPaths, VideoCodec};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub fn run_smoke_test(paths: LumaClipPaths, mut config: AppConfig, secs: u64) -> Result<()> {
    // Ensure smoke test actually exercises the live GPU capture pipeline even if
    // the user's saved config.toml currently has `replay_enabled = false` or
    // `allow_desktop_recording = false` (Game-Only Standby).
    config.replay_enabled = true;
    config.video.allow_desktop_recording = true;

    tracing::info!("Running live GPU RTX AV1/HDR smoke test for {secs}s...");
    let rec = RecorderHandle::start(paths, config.clone(), None)?;

    let target_secs = (secs as u32).clamp(1, 4);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let buffered = rec.telemetry_snapshot().buffered_secs;
        if buffered >= target_secs {
            break;
        }
        if Instant::now() >= deadline {
            if buffered == 0 {
                rec.shutdown();
                return Err(anyhow!(
                    "Smoke test timed out after 15s waiting for buffered GOPs"
                ));
            }
            tracing::warn!(
                "Smoke test timeout reached with {buffered}s buffered (target was {target_secs}s)"
            );
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let tel = rec.telemetry_snapshot();
    tracing::info!(
        "Live Telemetry: {}x{}@{}fps | codec={:?} | HDR={} (peak {} nits) | shader={:.2}ms | nvenc={:.2}ms | RAM={:.1} MB | VRAM={:.0} MB | repeated_frames={} | buffered={}s | dropped_gops={}",
        tel.width,
        tel.height,
        tel.fps,
        tel.codec,
        tel.is_hdr,
        tel.current_peak_nits,
        tel.gpu_shader_ms,
        tel.nvenc_encode_ms,
        tel.daemon_ram_mb,
        tel.gpu_vram_mb,
        tel.repeated_frames,
        tel.buffered_secs,
        tel.dropped_gops
    );

    let (clip_id, path_str) = rec.save_replay_blocking(Some(secs as u32))?;
    rec.shutdown();

    let path = PathBuf::from(&path_str);
    verify_smoke_test_mp4(&path, &tel, &config)?;

    println!("SMOKE_TEST_CLIP_ID={clip_id}");
    println!("SMOKE_TEST_MP4={}", path.display());
    println!("DECODE_INTEGRITY=PASS");
    Ok(())
}

fn resolve_ffprobe_near(ffmpeg_bin: &Path) -> PathBuf {
    if let Some(dir) = ffmpeg_bin.parent() {
        let sibling = dir.join("ffprobe.exe");
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from("ffprobe.exe")
}

fn verify_smoke_test_mp4(
    mp4_path: &Path,
    tel: &lumaclip_core::DaemonTelemetry,
    config: &AppConfig,
) -> Result<()> {
    let ffmpeg_bin = lumaclip_export::resolve_ffmpeg_binary(config.ffmpeg_path.as_deref())?;
    let ffprobe_bin = resolve_ffprobe_near(&ffmpeg_bin);

    let probe = Command::new(&ffprobe_bin)
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,codec_name,pix_fmt,color_range,color_space,color_transfer,color_primaries",
            "-of",
            "json",
            &mp4_path.to_string_lossy(),
        ])
        .output()
        .with_context(|| format!("Failed to execute {}", ffprobe_bin.display()))?;

    if !probe.status.success() {
        return Err(anyhow!(
            "ffprobe failed on {}: {}",
            mp4_path.display(),
            String::from_utf8_lossy(&probe.stderr)
        ));
    }

    let json: serde_json::Value = serde_json::from_slice(&probe.stdout)
        .context("Failed to parse ffprobe JSON output")?;
    let streams = json["streams"]
        .as_array()
        .context("ffprobe JSON missing streams array")?;

    let video_stream = streams
        .iter()
        .find(|s| s["codec_type"].as_str() == Some("video"))
        .context("Smoke test MP4 has no video stream")?;

    let expected_codec = match tel.codec {
        VideoCodec::Av110Bit => "av1",
        VideoCodec::Hevc10Bit => "hevc",
    };
    let actual_codec = video_stream["codec_name"].as_str().unwrap_or("");
    if actual_codec != expected_codec {
        return Err(anyhow!(
            "Smoke test video codec mismatch: expected '{expected_codec}', got '{actual_codec}'"
        ));
    }

    if tel.is_hdr || config.video.ten_bit_sdr {
        let pix_fmt = video_stream["pix_fmt"].as_str().unwrap_or("");
        if pix_fmt != "yuv420p10le" {
            return Err(anyhow!(
                "Smoke test pixel format mismatch: expected 'yuv420p10le', got '{pix_fmt}'"
            ));
        }
    }

    let color_range = video_stream["color_range"].as_str().unwrap_or("");
    if color_range != "tv" {
        return Err(anyhow!(
            "Smoke test color_range mismatch: expected 'tv', got '{color_range}'"
        ));
    }

    if tel.is_hdr {
        let cs = video_stream["color_space"].as_str().unwrap_or("");
        let trc = video_stream["color_transfer"].as_str().unwrap_or("");
        let prim = video_stream["color_primaries"].as_str().unwrap_or("");
        if !cs.contains("bt2020") || trc != "smpte2084" || prim != "bt2020" {
            return Err(anyhow!(
                "Smoke test HDR color metadata mismatch: space='{cs}', transfer='{trc}', primaries='{prim}'"
            ));
        }
    }

    if !tel.active_audio_tracks.is_empty() {
        let has_aac = streams.iter().any(|s| {
            s["codec_type"].as_str() == Some("audio") && s["codec_name"].as_str() == Some("aac")
        });
        if !has_aac {
            return Err(anyhow!("Smoke test MP4 has no AAC audio stream"));
        }
    }

    let decode_out = Command::new(&ffmpeg_bin)
        .args([
            "-v",
            "error",
            "-i",
            &mp4_path.to_string_lossy(),
            "-f",
            "null",
            "-",
        ])
        .output()
        .with_context(|| format!("Failed to execute {}", ffmpeg_bin.display()))?;

    let stderr = String::from_utf8_lossy(&decode_out.stderr);
    if !decode_out.status.success() || !stderr.trim().is_empty() {
        return Err(anyhow!(
            "ffmpeg decode integrity check failed (status={}): {}",
            decode_out.status,
            stderr.trim()
        ));
    }

    Ok(())
}
