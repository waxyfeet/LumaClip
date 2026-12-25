//! Which picture of a clip ends up in a picture file, with a real FFmpeg.

use crate::cut_tests::{Bench, FPS};
use crate::pictures::*;
use crate::{run_export, ToneMapParams};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// The number of the picture on screen at `ms` in a test clip. The editor's times are whole
/// milliseconds, so half of one may be missing.
fn on_screen(ms: u64, pictures: u64) -> u32 {
    ((2 * ms + 1) * FPS as u64 / 2000).min(pictures - 1) as u32
}

#[test]
fn a_still_is_the_picture_on_screen_also_at_the_end() {
    let Some(bench) = Bench::new("still") else { return };
    let clip = bench.clip("clip.mp4", 7, 1, "");
    // The same with 1.98 s of the recording hidden before the start.
    let trim = run_export(&bench.request(&clip, "trim.mp4", (5_000, 7_000), 1), |_| {}).unwrap();
    let (png, bmp, jpeg, webp) =
        (bench.path("s.png"), bench.path("s.bmp"), bench.path("s.jpg"), bench.path("s.webp"));
    let check = |clip: &Path, at_ms: u64, wanted: u32| {
        let args = still_args(clip, seek_to(clip, at_ms), None, None, &png, &bmp);
        bench.run(&args.iter().map(String::as_str).collect::<Vec<_>>());
        let (tone, never) = (ToneMapParams::default(), AtomicBool::new(false));
        render_sdr_still(clip, at_ms, false, 0, &tone, &jpeg, &never, Some(&bench.ffmpeg)).unwrap();
        generate_tonemapped_thumbnail(clip, &webp, at_ms, false, 0, Some(&bench.ffmpeg)).unwrap();
        for file in [&png, &bmp, &jpeg, &webp] {
            assert_eq!(bench.pictures(file), [wanted], "{at_ms} ms in {}", file.display());
        }
    };
    for at_ms in [0, 10, 2_999, 3_017, 6_983, 6_999, 7_000, 60_000] {
        check(&clip, at_ms, on_screen(at_ms, 420));
    }
    for at_ms in [0, 1_999, 5_000] {
        check(&trim.output_path, at_ms, 300 + on_screen(at_ms, 120));
    }
    bench.holds_only(&["clip.mp4", "s.bmp", "s.jpg", "s.png", "s.webp", "trim.mp4"]);
}

#[test]
fn a_picture_file_has_the_colours_of_the_film() {
    let Some(bench) = Bench::new("colours") else { return };
    let clip = bench.path("red.mp4");
    bench.run(&[
        "-f", "lavfi", "-i", "color=c=0xC8283C:s=256x144:r=60:d=1", "-vf",
        "format=gbrp,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,\
         setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv",
        "-c:v", "mpeg4", "-q:v", "2",
        &clip.to_string_lossy(),
    ]);
    let (jpeg, webp, dir) = (bench.path("s.jpg"), bench.path("s.webp"), bench.path("previews"));
    let (tone, never) = (ToneMapParams::default(), AtomicBool::new(false));
    render_sdr_still(&clip, 500, false, 0, &tone, &jpeg, &never, Some(&bench.ffmpeg)).unwrap();
    generate_tonemapped_thumbnail(&clip, &webp, 500, false, 0, Some(&bench.ffmpeg)).unwrap();
    let strip = generate_filmstrip_frames(&clip, &dir, 1_000, false, 0, 4, Some(&bench.ffmpeg), &never).unwrap();
    let of_strip = dir.join(format!("filmstrip_{}.jpg", strip[0]));
    let colour = |file: &Path| {
        let mut args = vec!["-i".into(), file.to_string_lossy().into_owned()];
        args.extend(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"].map(String::from));
        bench.run(&args.iter().map(String::as_str).collect::<Vec<_>>())[..3].to_vec()
    };
    let film = colour(&clip);
    assert!(film[0] > 190 && film[1] < 50, "{film:?}");
    for file in [&jpeg, &webp, &of_strip] {
        let picture = colour(file);
        let same = film.iter().zip(&picture).all(|(a, b)| a.abs_diff(*b) <= 4);
        assert!(same, "{picture:?} in {} where the film has {film:?}", file.display());
    }
}

#[test]
fn a_still_has_eight_bits_a_colour_whatever_the_recording_has() {
    let args = still_args(
        Path::new("in.mp4"),
        1.5,
        Some("tone".into()),
        Some("crop=100:100:0:0"),
        Path::new("a.png"),
        Path::new("a.bmp"),
    );
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    assert_eq!(
        args,
        [
            "-ss", "1.500000", "-i", "in.mp4", "-filter_complex",
            "[0:v:0]tone,crop=100:100:0:0,split[png][bmp]",
            "-map", "[png]", "-frames:v", "1", "-pix_fmt", "rgb24", "-update", "1", "a.png",
            "-map", "[bmp]", "-frames:v", "1", "-pix_fmt", "bgr24", "-update", "1", "a.bmp",
        ]
    );
}

#[test]
fn the_strip_shows_different_pictures_near_their_places() {
    let Some(bench) = Bench::new("strip") else { return };
    // Shorter apart than the key frames are, so that some places need another picture.
    let clip = bench.clip("clip.mp4", 14, 0, "");
    let dir = bench.path("previews");
    let never = AtomicBool::new(false);
    let strip =
        || generate_filmstrip_frames(&clip, &dir, 14_000, false, 0, 12, Some(&bench.ffmpeg), &never).unwrap();
    assert_eq!(strip(), (0..12).collect::<Vec<_>>());
    let files: Vec<PathBuf> = (0..12).map(|n| dir.join(format!("filmstrip_{n}.jpg"))).collect();
    let apart = 14.0 / 12.0;
    let numbers: Vec<u32> = files.iter().map(|file| bench.pictures(file)[0]).collect();
    for (n, &number) in numbers.iter().enumerate() {
        let off = number as f64 / FPS as f64 - (n as f64 + 0.5) * apart;
        assert!(off.abs() < apart / 2.0 + 0.001, "{numbers:?}");
    }
    assert!(numbers.is_sorted_by(|a, b| a < b), "{numbers:?}");
    assert!(numbers.contains(&181) && numbers.contains(&724), "{numbers:?}");
    // They stay for the next time.
    let made = std::fs::metadata(&files[0]).unwrap().modified().unwrap();
    assert_eq!(strip(), (0..12).collect::<Vec<_>>());
    assert_eq!(std::fs::metadata(&files[0]).unwrap().modified().unwrap(), made);

    // One that is stopped is an error, not a strip with holes.
    let (stopped, dir) = (AtomicBool::new(true), bench.path("stopped"));
    let ffmpeg = Some(bench.ffmpeg.as_path());
    assert!(generate_filmstrip_frames(&clip, &dir, 14_000, false, 0, 12, ffmpeg, &stopped).is_err());
    assert!(generate_filmstrip_part(&clip, &dir, 0, 9_000, false, 0, ffmpeg, &stopped).is_err());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn a_part_of_the_clip_without_a_picture_moves_none_of_the_others() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::LockFile;
    let Some(bench) = Bench::new("hole") else { return };
    let clip = bench.clip("clip.mp4", 14, 0, "");
    let len = std::fs::metadata(&clip).unwrap().len() as u32;
    // Another program may not read these bytes for as long as `held` is open.
    let held = std::fs::File::open(&clip).unwrap();
    unsafe { LockFile(HANDLE(held.as_raw_handle()), len / 2, 0, 20_000, 0).unwrap() };
    let (dir, never) = (bench.path("previews"), AtomicBool::new(false));
    let strip =
        generate_filmstrip_frames(&clip, &dir, 14_000, false, 0, 12, Some(&bench.ffmpeg), &never).unwrap();
    let there = |n: u64| dir.join(format!("filmstrip_{n}.jpg")).is_file();
    assert!(!(0..12).all(there) && strip.iter().all(|&n| there(n)), "{strip:?}");
    assert!(strip.len() == 12 && strip.is_sorted(), "{strip:?}");
    assert!((0..12).filter(|&n| there(n)).all(|n| strip[n as usize] == n), "{strip:?}");
}

#[test]
fn a_part_of_the_strip_gets_a_picture_for_each_key_frame() {
    let Some(bench) = Bench::new("part") else { return };
    let clip = bench.clip("clip.mp4", 20, 1, "");
    // A folder may have a sign in its name that means something to FFmpeg.
    let dir = bench.path("100%d");
    let never = AtomicBool::new(false);
    let part = |from_ms, to_ms| {
        generate_filmstrip_part(&clip, &dir, from_ms, to_ms, false, 0, Some(&bench.ffmpeg), &never).unwrap()
    };
    let picture = |frame: &StripFrame| bench.pictures(&dir.join(format!("filmstrip_{}.jpg", frame.number)))[0];

    // Key frames are pictures 0, 181, 362, ... : 3.017 s, 6.033 s, 9.05 s, 12.067 s, 15.083 s.
    let first = part(7_000, 12_500);
    let times: Vec<(u64, u64)> = first.iter().map(|frame| (frame.at_ms, frame.number)).collect();
    assert_eq!(times, [(6_033, 1_006), (9_050, 1_009), (12_067, 1_012)]);
    assert_eq!(first.iter().map(picture).collect::<Vec<_>>(), [362, 543, 724]);

    // The next part makes only what is missing, here on both sides of what is there.
    let file = dir.join("filmstrip_1009.jpg");
    std::fs::write(&file, b"kept as it is").unwrap();
    let second = part(0, 20_000);
    assert_eq!(second.iter().map(|frame| frame.number).collect::<Vec<_>>(), [1_000, 1_003, 1_006, 1_009, 1_012, 1_015, 1_018]);
    assert_eq!(std::fs::read(&file).unwrap(), b"kept as it is");
    assert_eq!([0, 1, 5, 6].map(|n| picture(&second[n])), [0, 181, 905, 1_086]);

    // Between two key frames there is only the one before; past the end there is the last.
    assert_eq!(part(10_000, 11_000), [second[3]]);
    assert_eq!(part(30_000, 40_000), [second[6]]);
    let left = std::fs::read_dir(&dir).unwrap().count();
    assert_eq!(left, 7, "nothing unfinished stays behind");
}
