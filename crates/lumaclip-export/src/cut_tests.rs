//! What comes out of an export, picture by picture and sample by sample, with a real FFmpeg.
//! Without one on this computer these tests pass without looking at anything.

use super::*;
use std::process::Command;

/// Pictures a second in the test clips, unless a test says otherwise.
pub(crate) const FPS: u32 = 60;
/// The test clips' key frames: about every three seconds as in a recording, and like there
/// at times that are not whole milliseconds.
const KEY_FRAMES: u32 = 181;
const WIDTH: usize = 256;
const HEIGHT: usize = 144;

pub(crate) struct Bench {
    dir: PathBuf,
    pub(crate) ffmpeg: PathBuf,
    /// What the test clips are encoded with: something that needs no graphics card, unless a
    /// test says otherwise.
    encoder: &'static [&'static str],
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Bench {
    /// `None`: no FFmpeg here.
    pub(crate) fn new(name: &str) -> Option<Self> {
        let ffmpeg = resolve_ffmpeg_binary(None).ok()?;
        if !Command::new(&ffmpeg).arg("-version").output().is_ok_and(|out| out.status.success()) {
            eprintln!("skipping: ffmpeg not found");
            return None;
        }
        let dir = std::env::temp_dir().join(format!("lumaclip_cut_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let encoder = &["mpeg4", "-q:v", "2", "-sc_threshold", "1000000000", "-enc_time_base", "1:60000"];
        Some(Self { dir, ffmpeg, encoder })
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub(crate) fn run(&self, args: &[&str]) -> Vec<u8> {
        let out = Command::new(&self.ffmpeg)
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        out.stdout
    }

    /// A clip of `secs` with `lanes` sound lanes. Every picture shows its number in sixteen
    /// black and white bars, and the sound is noise, so that any place in it can be told
    /// from any other. `times` moves the pictures ("" for evenly spaced ones).
    pub(crate) fn clip(&self, name: &str, secs: u32, lanes: u32, times: &str) -> PathBuf {
        let path = self.path(name);
        let bars = format!(
            "nullsrc=size={WIDTH}x{HEIGHT}:rate={FPS}:duration={secs},\
             geq=lum='16+219*mod(floor(N/pow(2,floor(X/16))),2)':cb=128:cr=128{times}"
        );
        let mut args: Vec<String> = ["-f", "lavfi", "-i", &bars].map(String::from).to_vec();
        for lane in 0..lanes {
            let noise = format!("anoisesrc=seed={}:duration={secs}:amplitude=0.3:sample_rate=48000", lane + 1);
            args.extend(["-f", "lavfi", "-i", &noise].map(String::from));
        }
        for input in 0..=lanes {
            args.extend(["-map".into(), input.to_string()]);
        }
        let keys = KEY_FRAMES.to_string();
        args.extend(
            [
                "-g", &keys, "-bf", "0", "-fps_mode", "passthrough", "-video_track_timescale", "90000",
                "-c:a", "aac", "-aac_pns", "0", "-b:a", "192k", "-movflags", "+faststart", "-c:v",
            ]
            .map(String::from),
        );
        args.extend(self.encoder.iter().map(|arg| arg.to_string()));
        args.push(path.to_string_lossy().into_owned());
        self.run(&args.iter().map(String::as_str).collect::<Vec<_>>());
        path
    }

    /// The numbers of the pictures a player shows, in order.
    pub(crate) fn pictures(&self, path: &Path) -> Vec<u32> {
        let grey = self.run(&[
            "-i", &path.to_string_lossy(), "-map", "0:v:0", "-fps_mode", "passthrough",
            "-vf", &format!("scale={WIDTH}:{HEIGHT}:flags=area,format=gray"), "-f", "rawvideo", "-",
        ]);
        let middle = WIDTH * HEIGHT / 2;
        grey.chunks_exact(WIDTH * HEIGHT)
            .map(|picture| (0..16).filter(|bar| picture[middle + bar * 16 + 8] > 125).map(|bar| 1 << bar).sum())
            .collect()
    }

    /// The left channel of one lane as a player plays it, from the start of the file.
    fn sound(&self, path: &Path, lane: u32) -> Vec<i16> {
        let pcm = self.run(&[
            "-i", &path.to_string_lossy(), "-map", &format!("0:a:{lane}"),
            "-af", "aresample=async=1:first_pts=0", "-ac", "1", "-f", "s16le", "-",
        ]);
        pcm.chunks_exact(2).map(|s| i16::from_le_bytes([s[0], s[1]])).collect()
    }

    pub(crate) fn request(&self, input: &Path, output: &str, range_ms: (u64, u64), lanes: u8) -> ExportRequest {
        ExportRequest {
            input_path: input.to_path_buf(),
            output_path: self.path(output),
            start_ms: range_ms.0,
            end_ms: range_ms.1,
            src_width: WIDTH as u32,
            src_height: HEIGHT as u32,
            src_fps: FPS,
            src_is_hdr: false,
            src_max_cll: 0,
            tracks: (0..lanes)
                .map(|track_index| TrackMixSetting { track_index, muted: false, gain: 1.0, noise_reduction: false })
                .collect(),
            mode: ExportMode::LosslessHdr,
            normalize_loudness: false,
            ffmpeg_override: Some(self.ffmpeg.clone()),
            edits: EditOptions::default(),
            supports_av1_hw: false,
            preserve_audio_tracks: true,
            output: None,
            replaces_original: false,
            src_video: None,
        }
    }

    /// Nothing but the named files is left in the folder.
    pub(crate) fn holds_only(&self, names: &[&str]) {
        let mut found: Vec<String> = std::fs::read_dir(&self.dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        found.sort();
        assert_eq!(found, names);
    }
}

/// Where in `whole` (samples) `part` begins, looked for within 2 ms of `near`. `None` when it
/// is not in there exactly: then it was encoded again.
fn found_at(part: &[i16], whole: &[i16], near: i64) -> Option<i64> {
    let part = &part[..part.len().min(24_000)];
    (0..=96).flat_map(|off| [near + off, near - off]).find(|&at| {
        at >= 0 && whole.get(at as usize..at as usize + part.len()) == Some(part)
    })
}

/// The number of the picture that is on screen at `ms` of an evenly spaced clip.
fn picture_at(ms: u64) -> u32 {
    ((ms + 1) as f64 * FPS as f64 / 1000.0).ceil() as u32 - 1
}

#[test]
fn a_copied_trim_shows_exactly_the_chosen_pictures_and_plays_exactly_their_sound() {
    let Some(bench) = Bench::new("exact") else { return };
    copied_trims_are_exact(&bench);
}

/// The recorder stores the pictures as they come. An edited clip can have some of them before
/// others that are shown earlier but built on them.
#[test]
fn a_trim_is_exact_also_when_the_pictures_are_stored_in_another_order() {
    let Some(mut bench) = Bench::new("order") else { return };
    bench.encoder = &[
        "mpeg4", "-q:v", "2", "-sc_threshold", "1000000000", "-enc_time_base", "1:60000", "-bf", "2",
        "-flags", "+cgop",
    ];
    copied_trims_are_exact(&bench);

    // What such a trim hides after its end stays hidden in whatever is made of it.
    let trim = |from: &str, to: &str, range| {
        let result = run_export(&bench.request(&bench.path(from), to, range, 2), |_| {}).unwrap();
        bench.pictures(&result.output_path)
    };
    assert_eq!(trim("clip.mp4", "one.mp4", (4_000, 7_100)), (240..426).collect::<Vec<_>>());
    assert_eq!(trim("one.mp4", "two.mp4", (500, 9_000)), (270..426).collect::<Vec<_>>());
    assert_eq!(trim("two.mp4", "three.mp4", (0, 1_020)), (270..332).collect::<Vec<_>>());
    let mut req = bench.request(&bench.path("one.mp4"), "edit.mp4", (0, 9_000), 2);
    req.edits.cut_ranges = vec![CutRangeMs { start_ms: 1_000, end_ms: 2_000 }];
    let file = req.output_path.to_string_lossy();
    let (args, _) = without_card(&req, &["mjpeg", "-q:v", "3", "-strict", "unofficial"], &[&file]);
    ffmpeg::run_ffmpeg(&bench.ffmpeg, &args, 2.1, &AtomicBool::new(false), &mut |_| {}).unwrap();
    assert_eq!(bench.pictures(&req.output_path), (240..300).chain(360..426).collect::<Vec<_>>());
}

/// The same with what the program itself makes of a clip that is cut in the middle.
#[test]
#[ignore = "uses the graphics card's encoder"]
fn a_trim_of_an_edited_clip_is_exact() {
    let Some(bench) = Bench::new("edited") else { return };
    let clip = bench.clip("clip.mp4", 10, 1, "");
    let sdr = ExportMode::GpuToneMapSdr { tonemap: ToneMapParams::default(), use_av1: false };
    for (mode, supports_av1_hw) in [(ExportMode::LosslessHdr, false), (ExportMode::LosslessHdr, true), (sdr, false)] {
        let mut req = bench.request(&clip, "edit.mp4", (0, 10_000), 1);
        req.edits.cut_ranges = vec![CutRangeMs { start_ms: 2_000, end_ms: 3_000 }];
        (req.mode, req.supports_av1_hw) = (mode, supports_av1_hw);
        let encoder = run_export(&req, |_| {}).unwrap().video_encoder;
        let all = bench.pictures(&req.output_path);
        assert_eq!(all, (0..120).chain(180..600).collect::<Vec<_>>(), "{encoder:?}");
        for (start, end) in [(0, 2_000), (3_017, 5_000), (3_034, 5_000), (4_500, 4_600), (5_990, 7_123), (7_000, 20_000)] {
            let trim = run_export(&bench.request(&req.output_path, "trim.mp4", (start, end), 1), |_| {}).unwrap();
            let last = (picture_at(end - 1) as usize).min(all.len() - 1);
            let wanted = &all[picture_at(start) as usize..=last];
            assert_eq!(bench.pictures(&trim.output_path), wanted, "{encoder:?}, {start} to {end}");
            let secs = wanted.len() as f64 / FPS as f64;
            assert!((trim.duration_ms as f64 / 1000.0 - secs).abs() < 0.002, "{encoder:?}, {start} to {end}");
        }
    }
}

/// The same with the formats of a real recording.
#[test]
#[ignore = "uses the graphics card's encoder"]
fn a_copied_trim_of_hevc_and_av1_is_exact() {
    for encoder in [HEVC, AV1] {
        let Some(mut bench) = Bench::new("exact_nvenc") else { return };
        bench.encoder = encoder;
        copied_trims_are_exact(&bench);
    }
}

const HEVC: &[&str] = &["hevc_nvenc", "-pix_fmt", "p010le", "-tag:v", "hvc1", "-preset", "p4", "-cq", "20"];
const AV1: &[&str] = &["av1_nvenc", "-pix_fmt", "p010le", "-preset", "p4", "-cq", "20"];

fn copied_trims_are_exact(bench: &Bench) {
    let clip = bench.clip("clip.mp4", 14, 2, "");
    let lanes = [bench.sound(&clip, 0), bench.sound(&clip, 1)];
    // On a key frame, one picture before and after it, far from one, from the very start,
    // and past the end.
    for (start, end) in
        [(3_017, 5_000), (3_000, 5_000), (3_034, 5_000), (5_990, 7_123), (4_500, 4_600), (0, 2_000), (10_000, 20_000)]
    {
        let result = run_export(&bench.request(&clip, "cut.mp4", (start, end), 2), |_| {}).unwrap();
        let (first, last) = (picture_at(start), (picture_at(end - 1)).min(839));
        let expected: Vec<u32> = (first..=last).collect();
        let name = format!("{start} to {end}");
        assert_eq!(bench.pictures(&result.output_path), expected, "{name}");

        let cut = Mp4Index::read(&result.output_path).unwrap();
        let secs = expected.len() as f64 / FPS as f64;
        assert!((cut.video.starts_at(), cut.starts_at()) == (0.0, 0.0), "{name}");
        assert!((cut.video.ends_at() - secs).abs() < 0.001, "{name}: {}", cut.video.ends_at());
        assert!((cut.ends_at() - secs).abs() < 0.001, "{name}: {}", cut.ends_at());
        for (lane, whole) in lanes.iter().enumerate() {
            // Right on a key frame the decoder lacks what came before, and needs one packet
            // to find its feet.
            let settled = if first % KEY_FRAMES == 0 { 1_024 } else { 0 };
            let part = &bench.sound(&result.output_path, lane as u32)[settled..];
            let near = first as i64 * 48_000 / FPS as i64 + settled as i64;
            let at = found_at(part, whole, near).unwrap_or_else(|| panic!("{name}: lane {lane} is not a copy"));
            assert!((at - near).abs() <= 1, "{name}: lane {lane} is {} samples off", at - near);
        }

        assert!(result.video_stream_copied);
        assert_eq!(result.duration_ms, (secs * 1000.0).round() as u64, "{name}");
        let ms = |picture: u32| (picture as f64 * 1000.0 / FPS as f64).round() as u64;
        assert_eq!(result.kept_segments_ms, [(ms(first), ms(last + 1))], "{name}");
        assert_eq!(result.hidden_lead_ms, ms(first % KEY_FRAMES), "{name}");
        // Of the sound only what the decoder needs is left before the start.
        assert!(cut.audio.iter().all(|lane| lane.hidden_lead_secs() < 0.065), "{name}");
    }
    bench.holds_only(&["clip.mp4", "cut.mp4"]);
}

#[test]
fn a_trim_of_a_trim_of_a_trim_is_as_good_as_the_first() {
    let Some(bench) = Bench::new("again") else { return };
    let clip = bench.clip("clip.mp4", 14, 1, "");
    let whole = bench.sound(&clip, 0);
    let mut first = 0;
    let mut input = clip.clone();
    for round in 0..10 {
        // Times that are not on a picture, now and then across a key frame.
        let start = 137 + round * 113;
        let long = Mp4Index::read(&input).unwrap().ends_at();
        let end = (long * 1000.0) as u64 - 150;
        let result = run_export(&bench.request(&input, &format!("cut{round}.mp4"), (start, end), 1), |_| {}).unwrap();
        first += picture_at(start);
        let shown = bench.pictures(&result.output_path);
        assert_eq!(shown, (first..first + shown.len() as u32).collect::<Vec<_>>(), "round {round}");
        assert_eq!(shown.len() as u32, picture_at(end - 1) + 1 - picture_at(start), "round {round}");
        let near = first as i64 * 48_000 / FPS as i64;
        let at = found_at(&bench.sound(&result.output_path, 0), &whole, near);
        // Each round may move the sound by the rounding of one time, a tenth of a millisecond
        // at most.
        assert!(at.is_some_and(|at| (at - near).abs() <= 48), "round {round}: {at:?} for {near}");
        input = result.output_path;
    }
}

#[test]
fn pictures_that_are_not_evenly_spaced_are_cut_exactly_as_well() {
    let Some(bench) = Bench::new("uneven") else { return };
    // Everything after picture 200 is 7 ms late, and after picture 300 nothing is recorded
    // for 0.7 s.
    let clip = bench.clip(
        "clip.mp4",
        10,
        1,
        ",settb=1/60000,setpts='(N/60+gte(N,200)*0.007+gte(N,300)*0.7)/TB'",
    );
    let index = Mp4Index::read(&clip).unwrap();
    let times: Vec<f64> = index.video.shown().iter().map(|f| f.at).collect();
    assert_eq!(times.len(), 600);
    for (first, last) in [(199usize, 260usize), (200, 260), (250, 299), (250, 400), (300, 420), (437, 560)] {
        let range = ((times[first] * 1000.0) as u64 + 1, (times[last] * 1000.0) as u64 + 2);
        let result = run_export(&bench.request(&clip, "cut.mp4", range, 1), |_| {}).unwrap();
        assert_eq!(
            bench.pictures(&result.output_path),
            (first as u32..=last as u32).collect::<Vec<_>>(),
            "{range:?}"
        );
        let cut = Mp4Index::read(&result.output_path).unwrap();
        for (cut, whole) in cut.video.shown().iter().zip(&times[first..]) {
            assert!((cut.at - (whole - times[first])).abs() < 0.0001, "{range:?}");
        }
    }
}

/// A picture that cannot be decoded is left out, and FFmpeg calls that a success.
#[test]
#[ignore = "uses the graphics card's encoder"]
fn a_damaged_recording_is_not_replaced_by_what_is_left_of_it() {
    let Some(mut bench) = Bench::new("damaged") else { return };
    bench.encoder = HEVC;
    let clip = bench.clip("clip.mp4", 14, 0, "");
    let mut bytes = std::fs::read(&clip).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle..middle + 5_000].fill(0x5a);
    std::fs::write(&clip, &bytes).unwrap();
    let mut req = bench.request(&clip, "cut.mp4", (1_000, 13_000), 0);
    req.edits.cut_ranges = vec![CutRangeMs { start_ms: 2_000, end_ms: 3_000 }];
    // A new clip keeps what there is; in place of the recording it is refused.
    assert_eq!(run_export(&req, |_| {}).unwrap().duration_ms, 11_000);
    assert!(bench.pictures(&req.output_path).len() < 650);
    std::fs::remove_file(&req.output_path).unwrap();
    req.replaces_original = true;
    assert_eq!(format!("{:#}", run_export(&req, |_| {}).unwrap_err()), PART_UNREADABLE);
    bench.holds_only(&["clip.mp4"]);
}

/// The copy has the pictures a player shows of the trim, and not the ones hidden before them.
#[test]
#[ignore = "uses the graphics card's encoder"]
fn a_trim_can_be_shrunk_like_any_other_clip() {
    use crate::shrink::{run_shrink_cancellable, ShrinkRequest, ShrinkStrength};
    let Some(mut bench) = Bench::new("shrunk") else { return };
    for encoder in [HEVC, AV1] {
        bench.encoder = encoder;
        // Noise, so that there is something to take away.
        let clip = bench.clip("clip.mp4", 14, 2, ",noise=alls=40:allf=t");
        let whole = bench.sound(&clip, 1);
        let trim = run_export(&bench.request(&clip, "trim.mp4", (5_000, 13_000), 2), |_| {}).unwrap();
        assert_eq!(trim.hidden_lead_ms, 1_983);
        let req = ShrinkRequest {
            input_path: trim.output_path.clone(),
            output_path: bench.path("small.mp4"),
            strength: ShrinkStrength::Light,
            src_is_hdr: false,
            src_fps: FPS,
            supports_av1_hw: true,
            ffmpeg_override: Some(bench.ffmpeg.clone()),
        };
        let result = run_shrink_cancellable(&req, &AtomicBool::new(false), |_| {}).unwrap();
        assert!(result.written, "{:?}", result.note);
        assert_eq!(result.duration_ms, 8_000);
        assert_eq!(bench.pictures(&req.output_path), (300..780).collect::<Vec<_>>());
        let small = Mp4Index::read(&req.output_path).unwrap();
        assert_eq!((small.video.hidden_lead_secs(), small.audio.len()), (0.0, 2));
        let sound = bench.sound(&req.output_path, 1);
        assert_eq!(found_at(&sound[1_024..], &whole, 300 * 800 + 1_024), Some(300 * 800 + 1_024));
        // It gave up its share of what plays, and what was hidden on top of that.
        let hidden = Mp4Index::read(&trim.output_path).unwrap().video.hidden_bytes();
        let share = result.file_size_bytes as f64 / (result.source_bytes - hidden) as f64;
        assert!(hidden > 100_000 && (0.55..0.8).contains(&share), "{hidden} hidden, {share}");
        bench.holds_only(&["clip.mp4", "small.mp4", "trim.mp4"]);
        std::fs::remove_file(&req.output_path).unwrap();
    }
}

#[test]
#[ignore = "uses the graphics card's encoder"]
fn a_trim_that_is_encoded_again_has_the_same_pictures_at_the_same_times() {
    let Some(mut bench) = Bench::new("encoded") else { return };
    bench.encoder = AV1;
    let clip = bench.clip(
        "clip.mp4",
        10,
        2,
        ",settb=1/60000,setpts='(N/60+gte(N,200)*0.007+gte(N,300)*0.7)/TB'",
    );
    let times: Vec<f64> = Mp4Index::read(&clip).unwrap().video.shown().iter().map(|f| f.at).collect();
    let whole = bench.sound(&clip, 1);
    let ms = |picture: usize| (times[picture] * 1000.0) as u64 + 1;
    let sdr = |use_av1| ExportMode::GpuToneMapSdr { tonemap: ToneMapParams::default(), use_av1 };
    let discord = ExportMode::DiscordAutoFit {
        limit_mb: 10,
        use_av1: false,
        tonemap: ToneMapParams::default(),
    };
    for (name, mode) in [("sdr", sdr(false)), ("av1", sdr(true)), ("discord", discord)] {
        for (first, last) in [(181, 260), (199, 300), (250, 400), (437, 560)] {
            let mut req = bench.request(&clip, "cut.mp4", (ms(first), ms(last) + 1), 2);
            req.mode = mode.clone();
            req.supports_av1_hw = true;
            req.replaces_original = true;
            let result = run_export(&req, |_| {}).unwrap();
            let shown: Vec<u32> = (first as u32..=last as u32).collect();
            assert_eq!(bench.pictures(&result.output_path), shown, "{name} {first}");
            let cut = Mp4Index::read(&result.output_path).unwrap();
            for (cut, whole) in cut.video.shown().iter().zip(&times[first..]) {
                assert!((cut.at - (whole - times[first])).abs() < 0.0001, "{name} {first}");
            }
            assert_eq!(result.hidden_lead_ms, 0, "{name} {first}");
            assert!(!result.video_stream_copied);
            let sound = bench.sound(&result.output_path, 1);
            let near = (times[first] * 48_000.0).round() as i64;
            assert_eq!(
                found_at(&sound[1_024..], &whole, near + 1_024).is_some(),
                name != "discord",
                "{name} {first}"
            );
        }
    }

    // Two pieces, then slower and faster.
    let mut req = bench.request(&clip, "cut.mp4", (ms(20), ms(350) + 1), 2);
    req.edits.cut_ranges = vec![CutRangeMs { start_ms: ms(100), end_ms: ms(190) }];
    let pieces: Vec<u32> = (20..100).chain(190..=350).collect();
    req.replaces_original = true;
    for (speed, all) in [(1.0, true), (0.5, true), (2.0, false)] {
        req.edits.speed = speed;
        let result = run_export(&req, |_| {}).unwrap();
        let shown = bench.pictures(&result.output_path);
        if all {
            assert_eq!(shown, pieces, "{speed}");
        } else {
            assert!(shown.iter().all(|n| pieces.contains(n)) && shown.len() * 2 >= pieces.len() - 4, "{speed}: {shown:?}");
        }
        let secs = (times[100] - times[20] + times[351] - times[190]) / speed as f64;
        assert!((result.duration_ms as f64 / 1000.0 - secs).abs() < 0.05, "{speed}: {}", result.duration_ms);
    }
}

/// Pictures like a recording's: nothing in them says how many a second there are.
const NO_RATE: &[&str] = &["mjpeg", "-q:v", "3", "-pix_fmt", "yuvj420p", "-enc_time_base", "1:90000"];

/// How a recorder can come to its picture times (in seconds, `N` counts the pictures), how
/// many a second it was set to, and how many FFmpeg takes them for.
const TIMES: &[(&str, u32, f64)] = &[
    ("N/60", 60, 60.0),
    ("N/120", 120, 120.0),
    // Woken up a little late, now more, now less.
    ("N/60+mod(N*7919,97)*0.00001", 60, 60.0),
    ("N/120+mod(N*7919,97)*0.00004", 120, 90_000.0),
    // One picture that came late.
    ("N/60+eq(N,10)*0.005", 60, 60.0),
    ("N/60+eq(N,10)*0.0077", 60, 120.0),
    ("N/60+eq(N,98)*0.0077", 60, 120.0),
    ("N/60+eq(N,99)*0.0077", 60, 60.0),
    ("N/120+eq(N,30)*0.004", 120, 240.0),
    // The game kept the recorder waiting, once and now and then.
    ("N/60+gte(N,40)*0.3", 60, 60.0),
    ("N/60+floor(N/33)*0.0043", 60, 59.57),
    ("N/120+floor(N/20)*0.0053", 120, 240.0),
    // Every picture took too long.
    ("N/57.3+mod(N*7919,97)*0.000004", 60, 57.0),
    ("N/118.8+mod(N*7919,97)*0.000004", 120, 120.0),
    ("N/112+mod(N*7919,97)*0.000004", 120, 90_000.0),
];

fn clip_with_times(bench: &Bench, times: &str) -> PathBuf {
    bench.clip("clip.mp4", 3, 1, &format!(",settb=1/90000,setpts='({times})/TB'"))
}

/// The command line that the program runs for an export, but with another encoder than one of
/// the graphics card's, and what it wants to see in the new file.
fn without_card(req: &ExportRequest, encoder: &[&str], output: &[&str]) -> (Vec<String>, Wanted) {
    let source = Mp4Index::read(&req.input_path).unwrap();
    let kept = compute_kept_segments_ms(req.start_ms, req.end_ms, &req.edits.cut_ranges);
    let pieces = whole_pictures(&source, &kept);
    let args =
        build_export_args_for_segments(req, &req.output_path, &pieces, None, Some(&source), false, None);
    let wanted = Wanted::from_recording(req, Some(&source), &pieces, req.edits.speed, &args);
    let mut args = args.into_iter();
    let mut swapped = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-preset" | "-multipass" | "-rc" | "-rc-lookahead" | "-spatial-aq" | "-temporal-aq" | "-cq"
            | "-tag:v" | "-profile:v" | "-b:v" | "-maxrate" | "-bufsize" => drop(args.next()),
            "-c:v" => {
                args.next();
                swapped.push(arg);
                swapped.extend(encoder.iter().map(|arg| arg.to_string()));
            }
            _ => swapped.push(arg),
        }
    }
    swapped.pop();
    swapped.extend(output.iter().map(|arg| arg.to_string()));
    (swapped, wanted)
}

/// Encodes nothing, only looks at how it would be done.
const JUST_LOOK: [&[&str]; 2] = [&["wrapped_avframe"], &["-f", "null", "-"]];

/// How many pictures a second an encoder is told that is run like this.
fn told(bench: &Bench, args: &[String]) -> f64 {
    let args = args.iter().map(|arg| if arg == "error" { "info" } else { arg });
    let out = Command::new(&bench.ffmpeg).args(args).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    let told = said.split("Output #0").nth(1).and_then(|said| said.split(" fps").next()).unwrap();
    let told = told.rsplit(", ").next().unwrap();
    match told.strip_suffix('k') {
        Some(thousands) => thousands.parse::<f64>().unwrap() * 1000.0,
        None => told.parse().unwrap(),
    }
}

#[test]
fn what_ffmpeg_takes_for_the_frame_rate_is_known_beforehand() {
    let Some(mut bench) = Bench::new("guess") else { return };
    bench.encoder = NO_RATE;
    for &(times, set_to, taken_for) in TIMES {
        let clip = clip_with_times(&bench, times);
        let mut args = ["-i", &clip.to_string_lossy(), "-fps_mode", "passthrough", "-c:v"].map(String::from).to_vec();
        args.extend(JUST_LOOK.concat().into_iter().map(String::from));
        let fps = told(&bench, &args);
        assert_eq!(fps, taken_for, "{times}");
        let video = Mp4Index::read(&clip).unwrap().video;
        let guesses = video.beginning.guesses();
        assert!(guesses.iter().any(|guess| (guess / fps - 1.0).abs() < 0.001), "{times}: {guesses:?}");
        // A shrink keeps the times, so its ceiling makes up for a rate that is twice too high.
        let twice = guesses == [2.0 * set_to as f64];
        for known in [Some(set_to), None] {
            let factor = frame_rate::ceiling_factor(&video, known);
            assert!((factor - if twice { 2.0 } else { 1.0 }).abs() < 0.01, "{times}: {factor}");
        }
    }
}

#[test]
fn an_encoder_is_told_how_many_pictures_a_second_it_gets() {
    let Some(mut bench) = Bench::new("told") else { return };
    bench.encoder = NO_RATE;
    let tonemap = ToneMapParams::default();
    let sdr = ExportMode::GpuToneMapSdr { tonemap, use_av1: false };
    let discord = ExportMode::DiscordAutoFit { limit_mb: 10, use_av1: false, tonemap };
    for &(times, fps, _) in TIMES {
        let clip = clip_with_times(&bench, times);
        let mut req = bench.request(&clip, "copy.mp4", (100, 1_400), 1);
        req.edits.cut_ranges = vec![CutRangeMs { start_ms: 500, end_ms: 800 }];
        req.src_fps = fps;
        for (mode, speed, expected) in [
            (&req.mode.clone(), 1.0, fps),
            (&sdr, 1.0, fps),
            (&discord, 1.0, 60),
            (&discord, 0.5, fps / 2),
        ] {
            req.mode = mode.clone();
            req.edits.speed = speed;
            let told = told(&bench, &without_card(&req, JUST_LOOK[0], JUST_LOOK[1]).0);
            assert!((told / expected as f64 - 1.0).abs() < 0.06, "{times}, {speed}, {mode:?}: {told}");
        }
    }
}

/// Where the rate has to be stated the pictures come evenly, and none is lost to that.
#[test]
fn a_picture_that_came_late_is_not_lost_when_the_frame_rate_is_stated() {
    let Some(mut bench) = Bench::new("stated") else { return };
    bench.encoder = NO_RATE;
    for (times, fps, repeated) in [
        ("N/60+eq(N,10)*0.0077", 60, 0..=0),
        ("N/60+eq(N,10)*0.0162+eq(N,11)*0.0081", 60, 0..=1),
        ("N/112+mod(N*7919,97)*0.000004", 120, 8..=11),
        // From elsewhere, where nothing was recorded while nothing moved: 46 is the average.
        ("N/60+floor(N/12)*3.5/60", 46, 14..=20),
        // The same with one pause, so that the average is not far from what it is without.
        ("N/60+eq(N,10)*0.0077+gte(N,145)*0.15", 57, 0..=1),
        ("N/60+eq(N,10)*0.0077+gte(N,150)*0.28", 55, 0..=1),
        ("N/120+eq(N,30)*0.004+gte(N,330)*0.25", 110, 0..=1),
    ] {
        let clip = clip_with_times(&bench, times);
        let mut req = bench.request(&clip, "copy.mp4", (0, 1_500), 1);
        req.edits.cut_ranges = vec![CutRangeMs { start_ms: 500, end_ms: 800 }];
        req.src_fps = fps;
        let file = req.output_path.to_string_lossy();
        let (args, wanted) = without_card(&req, &["mjpeg", "-q:v", "3", "-strict", "unofficial"], &[&file]);
        assert!(args.windows(2).any(|pair| pair == ["-fps_mode", "cfr"]), "{times}: {args:?}");
        let run = ffmpeg::run_ffmpeg(&bench.ffmpeg, &args, 1.2, &AtomicBool::new(false), &mut |_| {});
        let evened = run.unwrap();
        assert!(evened.left_out == 0 && repeated.contains(&evened.repeated), "{times}: {evened:?}");

        let mut shown = bench.pictures(&req.output_path);
        assert_eq!(wanted.pictures, Some(shown.len() - evened.repeated), "{times}");
        assert_eq!(wanted.missing_pictures(&Mp4Index::read(&req.output_path).unwrap(), evened), None);
        shown.dedup();
        assert_eq!(wanted.pictures, Some(shown.len()), "{times}: {shown:?}");
        assert!(shown.is_sorted(), "{times}: {shown:?}");
    }
}

/// Told a wrong frame rate, the graphics card's encoder takes half the bits it may have, or
/// twice as many.
#[test]
#[ignore = "uses the graphics card's encoder"]
fn a_copy_is_as_large_whatever_times_its_pictures_have() {
    let Some(mut bench) = Bench::new("large") else { return };
    bench.encoder = &["hevc_nvenc", "-pix_fmt", "p010le", "-preset", "p4", "-cq", "20", "-enc_time_base", "1:90000"];
    let tonemap = ToneMapParams::default();
    let copies = |fps: u32, times: &str| {
        // Noise takes every bit that it is given.
        let noise = "scale=1920:1080:flags=neighbor,noise=alls=60:allf=t";
        let times = format!(",{noise},settb=1/90000,setpts='({times})/TB'");
        let clip = bench.clip("clip.mp4", 4 * fps / FPS, 1, &times);
        [
            ExportMode::LosslessHdr,
            ExportMode::GpuToneMapSdr { tonemap, use_av1: false },
            ExportMode::DiscordAutoFit { limit_mb: 5, use_av1: false, tonemap },
        ]
        .map(|mode| {
            let mut req = bench.request(&clip, "copy.mp4", (0, 3_900), 1);
            req.edits.cut_ranges = vec![CutRangeMs { start_ms: 500, end_ms: 800 }];
            (req.src_width, req.src_height, req.src_fps) = (1920, 1080, fps);
            req.supports_av1_hw = true;
            req.mode = mode;
            run_export(&req, |_| {}).unwrap().file_size_bytes as f64
        })
    };
    for (fps, uneven) in [
        (60, "N/60+eq(N,10)*0.0077"),
        (120, "N/120+eq(N,30)*0.004"),
        (120, "N/112+mod(N*7919,97)*0.000004"),
    ] {
        let (even, uneven) = (copies(fps, &format!("N/{fps}")), copies(fps, uneven));
        println!("{fps}: {even:?} {uneven:?}");
        for (copy, even) in uneven.iter().zip(even) {
            assert!((0.9..1.1).contains(&(copy / even)), "{uneven:?} instead of {even:?}");
        }
    }
}

#[test]
fn a_changed_lane_stays_in_step_next_to_a_copied_one() {
    let Some(bench) = Bench::new("changed") else { return };
    let clip = bench.clip("clip.mp4", 10, 3, "");
    let whole: Vec<Vec<i16>> = (0..3).map(|lane| bench.sound(&clip, lane)).collect();
    let mut req = bench.request(&clip, "cut.mp4", (4_321, 8_000), 3);
    req.tracks[0].gain = 0.5;
    req.tracks[1].muted = true;
    let result = run_export(&req, |_| {}).unwrap();
    let near = picture_at(4_321) as i64 * 800;
    assert_eq!(Mp4Index::read(&result.output_path).unwrap().audio.len(), 2);
    // The quieter lane: the place where it differs least from half the original.
    let quiet = bench.sound(&result.output_path, 0);
    let differs = |at: i64| -> i64 {
        (4_800..9_600).map(|i| (quiet[i] as i64 * 2 - whole[0][(at + i as i64) as usize] as i64).abs()).sum()
    };
    let best = (near - 100..near + 100).min_by_key(|&at| differs(at)).unwrap();
    assert!((best - near).abs() <= 1, "{} samples off", best - near);
    // The one that was not touched is a copy.
    assert_eq!(found_at(&bench.sound(&result.output_path, 1), &whole[2], near), Some(near));
}

#[test]
fn the_editor_plays_the_sound_of_a_trimmed_clip_in_step() {
    let Some(bench) = Bench::new("lanes") else { return };
    let clip = bench.clip("clip.mp4", 10, 2, "");
    let cut = bench.path("cut.mp4");
    run_export(&bench.request(&clip, "cut.mp4", (4_321, 8_000), 2), |_| {}).unwrap();
    let folder = bench.path("lanes");
    let never = AtomicBool::new(false);
    let lanes = extract_audio_tracks_and_peaks(&cut, &folder, 2, Some(&bench.ffmpeg), &never).unwrap();
    assert_eq!(lanes.len(), 2);
    for (n, lane) in lanes.iter().enumerate() {
        let alone = bench.sound(&lane.audio_path, 0);
        assert_eq!(found_at(&bench.sound(&cut, n as u32), &alone, 0), Some(0), "lane {n}");
    }
}

#[test]
fn a_recording_that_ends_too_soon_is_an_error_and_leaves_nothing_behind() {
    let Some(bench) = Bench::new("short") else { return };
    let clip = bench.clip("clip.mp4", 14, 1, "");
    // Its index is at the front, so the file opens as if nothing were missing.
    let bytes = std::fs::read(&clip).unwrap();
    std::fs::write(&clip, &bytes[..bytes.len() * 6 / 10]).unwrap();
    for replaces_original in [false, true] {
        let mut req = bench.request(&clip, "cut.mp4", (2_000, 13_000), 1);
        req.replaces_original = replaces_original;
        let err = format!("{:#}", run_export(&req, |_| {}).unwrap_err());
        assert!(err.contains("can only be read up to 0:08") || err.contains("cannot be read"), "{err}");
        bench.holds_only(&["clip.mp4"]);
        // What is there can still be saved.
        req.end_ms = 7_000;
        assert_eq!(run_export(&req, |_| {}).unwrap().duration_ms, 5_000);
        std::fs::remove_file(&req.output_path).unwrap();
    }
}

/// An export while another program opens the new file as soon as FFmpeg is through with it,
/// and keeps it for a moment or until the export has ended. `share` is what others may do
/// with the file meanwhile: 1 read it, 2 write to it, 4 delete it.
fn run_looked_at(req: &ExportRequest, share: u32, for_a_moment: bool) -> Result<ExportResult> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::{Duration, Instant};
    let file = temp_mp4_path(&req.output_path);
    let mut kept = None;
    let mut looked_at = false;
    // The export waits while it reports, so the other program always comes first.
    let result = run_export(req, |_| {
        let since = Instant::now();
        while !looked_at {
            // Refused for as long as FFmpeg writes to it, unless others may write to it too.
            match std::fs::OpenOptions::new().read(true).share_mode(share).open(&file) {
                Ok(held) if for_a_moment => {
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(300));
                        drop(held);
                    });
                    looked_at = true;
                }
                Ok(held) => {
                    kept = Some(held);
                    looked_at = true;
                }
                Err(e) => assert!(since.elapsed().as_secs() < 30, "{e}"),
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    assert!(looked_at);
    drop(kept);
    result
}

#[test]
fn a_new_file_that_another_program_looks_at_is_kept_all_the_same() {
    let Some(bench) = Bench::new("looked_at") else { return };
    let clip = bench.clip("clip.mp4", 14, 1, "");
    let req = bench.request(&clip, "cut.mp4", (1_000, 9_000), 1);
    for share in [1, 1 | 2] {
        assert_eq!(run_looked_at(&req, share, true).unwrap().duration_ms, 8_000, "{share}");
        bench.holds_only(&["clip.mp4", "cut.mp4"]);
        std::fs::remove_file(&req.output_path).unwrap();
    }
    // One that does not let go of it: the reason in plain words, and no unfinished file.
    let err = run_looked_at(&req, 1 | 4, false).unwrap_err();
    assert!(err.to_string().starts_with("Another program has the new file open"), "{err:#}");
    bench.holds_only(&["clip.mp4"]);
}

#[test]
fn a_part_that_cannot_be_read_from_the_drive_is_an_error() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::LockFile;
    let Some(bench) = Bench::new("locked") else { return };
    let clip = bench.clip("clip.mp4", 14, 1, "");
    let len = std::fs::metadata(&clip).unwrap().len() as u32;
    // Another program may not read these bytes for as long as `held` is open.
    let held = std::fs::File::open(&clip).unwrap();
    unsafe { LockFile(HANDLE(held.as_raw_handle()), len / 2, 0, 20_000, 0).unwrap() };
    for replaces_original in [false, true] {
        let mut req = bench.request(&clip, "cut.mp4", (2_000, 13_000), 1);
        req.replaces_original = replaces_original;
        let err = format!("{:#}", run_export(&req, |_| {}).unwrap_err());
        assert!(err.contains("can only be read up to") || err.contains("cannot be read"), "{err}");
        bench.holds_only(&["clip.mp4"]);
    }
}
