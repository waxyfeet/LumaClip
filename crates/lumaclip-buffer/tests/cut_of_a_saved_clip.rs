//! A clip as LumaClip saves it is cut to the picture without encoding it again: the export
//! reads the tables that the muxer writes, and FFmpeg follows them.

use lumaclip_buffer::{mux_gops_to_mp4, GopChunk, StoredAudioPacket, StoredVideoPacket};
use lumaclip_core::{ColorSpaceEpoch, HdrLightStats, VideoCodec};
use lumaclip_export::{
    resolve_ffmpeg_binary, run_export, EditOptions, ExportMode, ExportRequest, TrackMixSetting,
};
use std::path::{Path, PathBuf};
use std::process::Command;

const PER_GOP: usize = 180;
const PICTURES: usize = 4 * PER_GOP;

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ffmpeg(args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new(resolve_ffmpeg_binary(None).ok()?).args(["-v", "error"]).args(args).output().ok()?;
    if !out.status.success() {
        eprintln!("skipped: {}", String::from_utf8_lossy(&out.stderr));
    }
    out.status.success().then_some(out.stdout)
}

/// The sequence header in an AV1 packet, with its own header.
fn sequence_header(packet: &[u8]) -> Vec<u8> {
    let mut at = 0;
    loop {
        let (kind, mut size, mut len) = ((packet[at] >> 3) & 15, 0usize, 1);
        for shift in 0.. {
            let byte = packet[at + len];
            (size, len) = (size | ((byte & 127) as usize) << (7 * shift), len + 1);
            if byte < 128 {
                break;
            }
        }
        if kind == 1 {
            return packet[at..at + len + size].to_vec();
        }
        at += len + size;
    }
}

/// When picture `n` was captured, in microseconds. The clock of the buffer does not start at
/// 0, and a game does not always deliver.
fn captured_at(n: usize) -> i64 {
    7_000_000 + (n + n / 47) as i64 * 1_000_000 / 60
}

/// Twelve seconds as the recorder hands them over, with two sound tracks of which one starts
/// late, saved by the muxer. `None` when this computer's FFmpeg cannot make them.
fn saved_clip(to: &Path) -> Option<()> {
    let source = format!("testsrc2=s=320x180:r=60:d={}", PICTURES / 60);
    let ivf = ffmpeg(&[
        "-f", "lavfi", "-i", &source, "-pix_fmt", "yuv420p10le", "-c:v", "libsvtav1", "-preset", "12",
        "-g", "180", "-svtav1-params", "pred-struct=1", "-f", "ivf", "-",
    ])?;
    let adts = ffmpeg(&[
        "-f", "lavfi", "-i", "anoisesrc=r=48000:d=12:a=0.3:s=7", "-ac", "2", "-c:a", "aac", "-aac_pns", "0", "-f", "adts",
        "-",
    ])?;
    let (mut packets, mut at) = (Vec::new(), 32);
    while at < ivf.len() {
        let size = u32::from_le_bytes(ivf[at..at + 4].try_into().unwrap()) as usize;
        packets.push(ivf[at + 12..at + 12 + size].to_vec());
        at += 12 + size;
    }
    assert_eq!(packets.len(), PICTURES);
    let (mut sounds, mut at) = (Vec::new(), 0);
    while at < adts.len() {
        let size = (adts[at + 3] as usize & 3) << 11 | (adts[at + 4] as usize) << 3 | adts[at + 5] as usize >> 5;
        sounds.push(adts[at + 7..at + size].to_vec());
        at += size;
    }
    let sequence_header = sequence_header(&packets[0]);
    let gops: Vec<GopChunk> = (0..PICTURES / PER_GOP)
        .map(|gop| {
            let pictures = gop * PER_GOP..(gop + 1) * PER_GOP;
            let (from, to) = (captured_at(pictures.start), captured_at(pictures.end));
            let mut audio_packets = Vec::new();
            for (track_index, late) in [(0, 0), (1, 500_000)] {
                for (n, data) in sounds.iter().enumerate() {
                    let pts_us = captured_at(0) + late + n as i64 * 1024 * 1_000_000 / 48_000;
                    if (from..to).contains(&pts_us) {
                        audio_packets.push(StoredAudioPacket {
                            track_index,
                            track_name: format!("Track {track_index}"),
                            data: data.clone(),
                            pts_us,
                            duration_us: 21_333,
                        });
                    }
                }
            }
            GopChunk {
                gop_id: gop as u64,
                start_pts_us: from,
                end_pts_us: to,
                width: 320,
                height: 180,
                fps: 60,
                codec: VideoCodec::Av110Bit,
                color_epoch: ColorSpaceEpoch::SdrRec709,
                hdr_stats: HdrLightStats::default(),
                sequence_header: sequence_header.clone(),
                video_packets: pictures
                    .map(|n| StoredVideoPacket {
                        data: packets[n].clone(),
                        pts_us: captured_at(n),
                        duration_us: captured_at(n + 1) - captured_at(n),
                        is_keyframe: n % PER_GOP == 0,
                    })
                    .collect(),
                audio_packets,
                markers: vec![],
            }
        })
        .collect();
    mux_gops_to_mp4(&gops, to).unwrap();
    Some(())
}

/// Every picture a player shows, as its time in 1/90000 s and a checksum of what is in it.
fn pictures(clip: &Path) -> Vec<(i64, String)> {
    let clip = clip.to_str().unwrap();
    let list = ffmpeg(&[
        "-i", clip, "-map", "0:v:0", "-fps_mode", "passthrough", "-enc_time_base", "1:90000", "-f", "framemd5", "-",
    ]);
    String::from_utf8(list.unwrap())
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let columns: Vec<&str> = line.split(',').map(str::trim).collect();
            (columns[2].parse().unwrap(), columns[5].to_string())
        })
        .collect()
}

fn sound(clip: &Path, lane: u32) -> Vec<i16> {
    let map = format!("0:a:{lane}");
    let pcm = ffmpeg(&["-i", clip.to_str().unwrap(), "-map", &map, "-af", "aresample=async=1:first_pts=0", "-ac", "1", "-f", "s16le", "-"]);
    pcm.unwrap().chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]])).collect()
}

#[test]
fn a_saved_clip_is_cut_to_the_picture_without_encoding_it_again() {
    let folder = Folder(std::env::temp_dir().join(format!("lumaclip_cut_saved_{}", std::process::id())));
    std::fs::create_dir_all(&folder.0).unwrap();
    let (clip, cut) = (folder.0.join("clip.mp4"), folder.0.join("cut.mp4"));
    if saved_clip(&clip).is_none() {
        return;
    }
    let whole = pictures(&clip);
    assert_eq!(whole.len(), PICTURES);
    let lanes = [sound(&clip, 0), sound(&clip, 1)];

    for (start_ms, end_ms) in [(4_321, 9_876), (0, 5_000), (3_063, 3_500), (200, 2_000), (11_000, 60_000)] {
        let result = run_export(
            &ExportRequest {
                input_path: clip.clone(),
                output_path: cut.clone(),
                start_ms,
                end_ms,
                src_width: 320,
                src_height: 180,
                src_fps: 60,
                src_is_hdr: false,
                src_max_cll: 0,
                tracks: [0, 1]
                    .map(|track_index| TrackMixSetting { track_index, muted: false, gain: 1.0, noise_reduction: false })
                    .to_vec(),
                mode: ExportMode::LosslessHdr,
                normalize_loudness: false,
                ffmpeg_override: None,
                edits: EditOptions::default(),
                supports_av1_hw: false,
                preserve_audio_tracks: true,
                output: None,
                replaces_original: true,
                src_video: None,
            },
            |_| {},
        )
        .unwrap();
        assert!(result.video_stream_copied);

        // The picture on screen at the start, and every one up to the end, a millisecond being
        // 90 ticks: the same pictures, the same time apart.
        let (from, to) = (start_ms as i64 * 90, end_ms as i64 * 90);
        let first = whole.iter().rposition(|(at, _)| *at < from + 90).unwrap();
        let expected: Vec<(i64, String)> = whole[first..]
            .iter()
            .take_while(|(at, _)| *at < to)
            .map(|(at, picture)| (at - whole[first].0, picture.clone()))
            .collect();
        let got = pictures(&cut);
        assert!(got == expected, "{start_ms} to {end_ms}: {} pictures instead of {}", got.len(), expected.len());

        for (lane, whole_sound) in lanes.iter().enumerate() {
            let sound = sound(&cut, lane as u32);
            // Half a second in, when the late track has begun, or near the end of a short cut.
            let at = 24_000.min(sound.len() - 9_600);
            let (part, near) = (&sound[at..at + 4_800], whole[first].0 * 48 / 90 + at as i64);
            let off = (-96i64..=96).find(|off| {
                let from = (near + off) as usize;
                whole_sound.get(from..from + part.len()) == Some(part)
            });
            assert!(off.is_some_and(|off| off.abs() <= 1), "{start_ms} to {end_ms}: lane {lane} {off:?}");
        }
    }
}
