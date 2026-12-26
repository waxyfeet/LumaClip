//! Copies of a screenshot: the small one that the Library shows, and the one that goes out.
//! The screenshot's own file is only read.

use crate::ffmpeg::{finalize_tmp_file, resolve_ffmpeg_binary, run_by_route, tmp_path_with_ext, Turn};
use crate::pictures::{strings, AS_JPEG, AS_WEBP, NEVER};
use crate::{drive, Route};
use anyhow::{bail, Context, Result};
use lumaclip_core::PictureCrop;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// What goes out of a screenshot, ready for the clipboard.
#[derive(Debug, Clone, PartialEq)]
pub enum SharedPicture {
    /// Pixel by pixel as it was taken: a PNG, and the same as BMP for the programs that take
    /// nothing else.
    AsTaken { png: Vec<u8>, bmp: Vec<u8> },
    /// The PNG would have been larger than allowed.
    Jpeg(Vec<u8>),
}

/// How well a JPEG keeps the picture (FFmpeg's scale: 2 is the best), until one is small
/// enough. The first cannot be told from the PNG by eye.
const JPEG_QUALITIES: [&str; 4] = ["2", "4", "8", "16"];

/// Makes the Library's picture of a screenshot, 640 wide, on the processor and below normal
/// priority, like [`crate::generate_tonemapped_thumbnail`].
pub fn make_small_picture(picture: &Path, small: &Path, ffmpeg_override: Option<&Path>) -> Result<()> {
    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
    if let Some(folder) = small.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let _turn = Turn::wait(small);
    if crate::ffmpeg::is_nonempty_file(small) {
        // Somebody asked for the same one, and had the turn before.
        return Ok(());
    }
    let tmp = tmp_path_with_ext(small, "webp");
    let steps = format!("scale=640:-2:flags=lanczos,{AS_WEBP}");
    let made = run_by_route(&ffmpeg, Route::PROCESSOR, &NEVER, |_| {
        let mut args = strings(["-i", &picture.to_string_lossy(), "-frames:v", "1", "-vf", &steps]).to_vec();
        args.extend(strings(["-c:v", "libwebp", "-quality", "82", &tmp.to_string_lossy()]));
        args
    })
    .and_then(|()| finalize_tmp_file(&tmp, small));
    if made.is_err() {
        drive::remove(&tmp);
    }
    made.context("The small picture of the screenshot could not be made")
}

/// The part `crop` of a screenshot (`None`: all of it) in at most `max_bytes`: as it was
/// taken if that is small enough, otherwise as a JPEG of the same size in pixels.
pub fn copy_to_share(
    picture: &Path,
    crop: Option<PictureCrop>,
    max_bytes: u64,
    ffmpeg_override: Option<&Path>,
) -> Result<SharedPicture> {
    static COUNT: AtomicU64 = AtomicU64::new(1);
    let uid = format!("{}_{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
    let work = WorkFiles(std::env::temp_dir().join(format!("lumaclip_picture_{uid}")));
    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override)?;
    let run = |args: Vec<String>| run_by_route(&ffmpeg, Route::PROCESSOR, &NEVER, |_| args.clone());
    let read = |file: &Path| std::fs::read(file).with_context(|| format!("'{}' cannot be read", file.display()));
    let part = crop.map(|c| format!("crop={}:{}:{}:{}", c.width, c.height, c.x, c.y));

    let size = std::fs::metadata(picture).with_context(|| format!("'{}' is not there", picture.display()))?.len();
    // All of it in the file that is there already: that needs no new one.
    if part.is_some() || size <= max_bytes {
        let (png, bmp) = (work.file("png"), work.file("bmp"));
        run(exact_args(picture, part.as_deref(), &png, &bmp))?;
        let png = read(if part.is_some() { &png } else { picture })?;
        if png.len() as u64 <= max_bytes {
            return Ok(SharedPicture::AsTaken { png, bmp: read(&bmp)? });
        }
    }
    let jpeg = work.file("jpg");
    for quality in JPEG_QUALITIES {
        run(jpeg_args(picture, part.as_deref(), quality, &jpeg))?;
        let made = read(&jpeg)?;
        if !made.is_empty() && made.len() as u64 <= max_bytes {
            return Ok(SharedPicture::Jpeg(made));
        }
    }
    bail!("The picture does not fit into {:.1} MB", max_bytes as f64 / 1_000_000.0)
}

/// Eight bits a colour, as in the screenshot. Of all of it there is a PNG already: the
/// screenshot. Without `-pred` a PNG of a game is half as large again.
fn exact_args(picture: &Path, part: Option<&str>, png: &Path, bmp: &Path) -> Vec<String> {
    let mut args = strings(["-i", &picture.to_string_lossy()]).to_vec();
    if let Some(part) = part {
        args.extend(strings(["-filter_complex", &format!("[0:v:0]{part},split[png][bmp]")]));
        args.extend(strings(["-map", "[png]", "-frames:v", "1", "-pix_fmt", "rgb24", "-pred", "mixed"]));
        args.extend(strings(["-update", "1", &png.to_string_lossy(), "-map", "[bmp]"]));
    }
    args.extend(strings(["-frames:v", "1", "-pix_fmt", "bgr24", "-update", "1", &bmp.to_string_lossy()]));
    args
}

/// With a colour for every pixel, or thin red letters on black would fray.
fn jpeg_args(picture: &Path, part: Option<&str>, quality: &str, jpeg: &Path) -> Vec<String> {
    let colours = AS_JPEG.replace("yuvj420p", "yuvj444p");
    let steps = part.map_or(colours.clone(), |part| format!("{part},{colours}"));
    let mut args = strings(["-i", &picture.to_string_lossy(), "-frames:v", "1", "-vf", &steps]).to_vec();
    args.extend(strings(["-q:v", quality, "-update", "1", &jpeg.to_string_lossy()]));
    args
}

/// Files in the folder for temporary ones, gone when this is.
struct WorkFiles(PathBuf);

impl WorkFiles {
    fn file(&self, ending: &str) -> PathBuf {
        self.0.with_extension(ending)
    }
}

impl Drop for WorkFiles {
    fn drop(&mut self) {
        for ending in ["png", "bmp", "jpg"] {
            let file = self.file(ending);
            if file.exists() {
                drive::remove(&file);
            }
        }
    }
}
