//! What comes out of a screenshot, pixel by pixel, with a real FFmpeg.

use crate::cut_tests::Bench;
use crate::{copy_to_share, make_small_picture, write_still, SharedPicture, ToneMapParams};
use lumaclip_core::{PictureCrop, RawFrame, RawPixelFormat};
use std::path::{Path, PathBuf};

const WIDTH: u32 = 320;
const HEIGHT: u32 = 180;

/// Blue, green, red of a pixel. Every one is different from its neighbours.
fn colour(x: u32, y: u32) -> [u8; 3] {
    [(x * 7 + y) as u8, (y * 5 + x / 3) as u8, (x * 3 + y * 11) as u8]
}

/// A screenshot as LumaClip writes one.
fn screenshot(bench: &Bench, colour: impl Fn(u32, u32) -> [u8; 3]) -> PathBuf {
    let mut data = Vec::new();
    for (y, x) in (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| (y, x))) {
        data.extend(colour(x, y));
        data.push(255);
    }
    let mut frame = RawFrame {
        width: WIDTH,
        height: HEIGHT,
        format: RawPixelFormat::Bgra8,
        data,
    };
    let file = bench.path("shot.png");
    write_still(&mut frame, false, None, &ToneMapParams::default(), &file, None).unwrap();
    file
}

/// Width, height and the pixels (blue, green, red) of a picture file.
fn pixels(bench: &Bench, file: &Path) -> (u32, u32, Vec<u8>) {
    let name = file.to_string_lossy().into_owned();
    let bmp = bench.path("read.bmp");
    bench.run(&["-i", &name, "-frames:v", "1", "-pix_fmt", "bgr24", "-update", "1", &bmp.to_string_lossy()]);
    let bytes = std::fs::read(&bmp).unwrap();
    std::fs::remove_file(&bmp).unwrap();
    of_bmp(&bytes)
}

/// The lines of a BMP go from the bottom to the top, each filled up to four bytes.
fn of_bmp(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let number = |at: usize| i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let (start, width, height) = (number(10) as usize, number(18) as u32, number(22));
    let line = (width as usize * 3).next_multiple_of(4);
    let lines = height.unsigned_abs() as usize;
    let mut out = Vec::new();
    for y in 0..lines {
        let row = if height > 0 { lines - 1 - y } else { y };
        out.extend(&bytes[start + row * line..][..width as usize * 3]);
    }
    (width, height.unsigned_abs(), out)
}

fn expected(part: PictureCrop) -> Vec<u8> {
    let rows = part.y..part.y + part.height;
    rows.flat_map(|y| (part.x..part.x + part.width).flat_map(move |x| colour(x, y))).collect()
}

#[test]
fn a_screenshot_goes_out_as_it_was_taken_and_a_part_of_it_to_the_pixel() {
    let Some(bench) = Bench::new("share") else { return };
    let shot = screenshot(&bench, colour);
    let file = std::fs::read(&shot).unwrap();
    let all = PictureCrop { x: 0, y: 0, width: WIDTH, height: HEIGHT };
    // Places and sizes that no film could have: they are odd.
    let part = PictureCrop { x: 101, y: 33, width: 77, height: 51 };
    for crop in [None, Some(part)] {
        let made = copy_to_share(&shot, crop, 10_000_000, Some(&bench.ffmpeg)).unwrap();
        let SharedPicture::AsTaken { png, bmp } = made else { panic!("it is small enough") };
        let wanted = crop.unwrap_or(all);
        assert_eq!(png == file, crop.is_none(), "all of it is the file itself");
        std::fs::write(bench.path("out.png"), &png).unwrap();
        for (what, seen) in [("PNG", pixels(&bench, &bench.path("out.png"))), ("BMP", of_bmp(&bmp))] {
            assert_eq!((seen.0, seen.1), (wanted.width, wanted.height), "{what}");
            assert!(seen.2 == expected(wanted), "the {what} has other pixels");
        }
    }
    assert_eq!(std::fs::read(&shot).unwrap(), file, "the screenshot itself is only read");
    bench.holds_only(&["out.png", "shot.png"]);
}

#[test]
fn what_is_too_large_goes_out_as_a_jpeg_of_the_same_size_in_the_same_colours() {
    let Some(bench) = Bench::new("share_jpeg") else { return };
    // Noise does not get small as a PNG. The left is of one colour.
    let noise = |x: u32, y: u32| {
        let mixed = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503_357)).wrapping_mul(2_246_822_519);
        (mixed ^ (mixed >> 15)).wrapping_mul(3_266_489_917) as u8
    };
    let shot = screenshot(&bench, |x, y| match x < 64 {
        true => [60, 40, 200],
        false => [noise(x, y), noise(y, x + 9), noise(x + 5, y * 3)],
    });
    let size = std::fs::metadata(&shot).unwrap().len();
    let small_part = PictureCrop { x: 0, y: 0, width: 200, height: 180 };
    let mut sizes = Vec::new();
    for (crop, max) in [(None, size - 1), (None, size / 3), (Some(small_part), size / 3)] {
        let made = copy_to_share(&shot, crop, max, Some(&bench.ffmpeg)).unwrap();
        let SharedPicture::Jpeg(jpeg) = made else { panic!("a PNG would be too large") };
        assert!(jpeg.len() as u64 <= max);
        sizes.push(jpeg.len());
        std::fs::write(bench.path("out.jpg"), &jpeg).unwrap();
        let (width, height, seen) = pixels(&bench, &bench.path("out.jpg"));
        let wanted = crop.map_or((WIDTH, HEIGHT), |c| (c.width, c.height));
        assert_eq!((width, height), wanted);
        let at = (height as usize / 2 * width as usize + 20) * 3;
        let near = seen[at..at + 3].iter().zip([60u8, 40, 200]).all(|(a, b)| a.abs_diff(b) <= 6);
        assert!(near, "{:?}", &seen[at..at + 3]);
    }
    assert!(sizes[1] < sizes[0], "less room, less quality: {sizes:?}");
    assert!(copy_to_share(&shot, None, 500, Some(&bench.ffmpeg)).is_err(), "nothing fits into that");
    assert!(copy_to_share(&bench.path("gone.png"), None, size, Some(&bench.ffmpeg)).is_err());
    bench.holds_only(&["out.jpg", "shot.png"]);
}

#[test]
fn the_library_gets_a_small_picture_in_the_same_colours() {
    let Some(bench) = Bench::new("share_small") else { return };
    let shot = screenshot(&bench, |_, _| [60, 40, 200]);
    let small = bench.path("small").join("a.webp");
    make_small_picture(&shot, &small, Some(&bench.ffmpeg)).unwrap();
    let (width, height, seen) = pixels(&bench, &small);
    assert_eq!((width, height), (640, 360));
    let near = seen[..3].iter().zip([60u8, 40, 200]).all(|(a, b)| a.abs_diff(b) <= 6);
    assert!(near, "{:?}", &seen[..3]);

    // It is made once.
    std::fs::write(&small, "kept").unwrap();
    make_small_picture(&shot, &small, Some(&bench.ffmpeg)).unwrap();
    assert_eq!(std::fs::read(&small).unwrap(), b"kept");
    std::fs::remove_file(&small).unwrap();
    assert!(make_small_picture(&bench.path("gone.png"), &small, Some(&bench.ffmpeg)).is_err());
    assert!(!small.exists());
}
