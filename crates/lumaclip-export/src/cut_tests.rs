//! What comes out of an export, picture by picture and sample by sample, with a real FFmpeg.
//! Without one on this computer these tests pass without looking at anything.

use super::*;
use std::process::Command;

/// Pictures a second in the test clips, unless a test says otherwise.
const FPS: u32 = 60;
/// The test clips' key frames: about every three seconds as in a recording, and like there
/// at times that are not whole milliseconds.
const KEY_FRAMES: u32 = 181;

struct Bench {
    dir: PathBuf,
    ffmpeg: PathBuf,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Bench {
    /// `None`: no FFmpeg here.
    fn new(name: &str) -> Option<Self> {
        let ffmpeg = resolve_ffmpeg_binary(None).ok()?;
        if !Command::new(&ffmpeg).arg("-version").output().is_ok_and(|out| out.status.success()) {
            eprintln!("skipping: ffmpeg not found");
            return None;
        }
        let dir = std::env::temp_dir().join(format!("lumaclip_cut_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Some(Self { dir, ffmpeg })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn run(&self, args: &[&str]) -> Vec<u8> {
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
    fn clip(&self, name: &str, secs: u32, lanes: u32, times: &str) -> PathBuf {
        let path = self.path(name);
        let bars = format!(
            "nullsrc=size=128x32:rate={FPS}:duration={secs},\
             geq=lum='16+219*mod(floor(N/pow(2,floor(X/8))),2)':cb=128:cr=128{times}"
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
                "-c:v", "mpeg4", "-q:v", "2", "-g", &keys, "-bf", "0", "-sc_threshold", "1000000000",
                "-fps_mode", "passthrough", "-enc_time_base", "1:60000", "-video_track_timescale", "90000",
                "-c:a", "aac", "-aac_pns", "0", "-b:a", "192k", "-movflags", "+faststart",
                &path.to_string_lossy(),
            ]
            .map(String::from),
        );
        self.run(&args.iter().map(String::as_str).collect::<Vec<_>>());
        path
    }

    /// The numbers of the pictures a player shows, in order.
    fn pictures(&self, path: &Path) -> Vec<u32> {
        let grey = self.run(&[
            "-i", &path.to_string_lossy(), "-map", "0:v:0", "-fps_mode", "passthrough",
            "-vf", "scale=128:32,format=gray", "-f", "rawvideo", "-",
        ]);
        grey.chunks_exact(128 * 32)
            .map(|picture| (0..16).filter(|bar| picture[128 * 16 + bar * 8 + 4] > 125).map(|bar| 1 << bar).sum())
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

    fn request(&self, input: &Path, output: &str, range_ms: (u64, u64), lanes: u8) -> ExportRequest {
        ExportRequest {
            input_path: input.to_path_buf(),
            output_path: self.path(output),
            start_ms: range_ms.0,
            end_ms: range_ms.1,
            src_width: 128,
            src_height: 32,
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
    fn holds_only(&self, names: &[&str]) {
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
