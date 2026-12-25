//! "Play the last 10 seconds": a short film that proves that LumaClip is recording.

use super::*;
use lumaclip_core::VideoCodec;
use lumaclip_export::{generate_preview_proxy, resolve_ffmpeg_binary, run_ffmpeg_with_progress_cancellable};

/// Mixing the sound of a minute takes a second. After this long something hangs.
const LONGEST_MIX: Duration = Duration::from_secs(60);

/// Writes `replay` as one video into [`LumaClipPaths::proof_dir`], where it is the only one
/// then.
///
/// The window has to be able to play it. It hears only the first sound track of a file, so all
/// of them are mixed into one, and it may not know HEVC, so that becomes H.264.
pub(super) fn make_proof(replay: &ReplaySnapshot, paths: &LumaClipPaths, cfg: &AppConfig) -> Result<PathBuf> {
    if replay.is_empty() {
        return Err(anyhow::Error::msg(NothingRecorded));
    }
    let dir = paths.proof_dir();
    std::fs::create_dir_all(&dir)?;
    let film = dir.join(format!("{}.mp4", Uuid::new_v4().simple()));
    let made = make_film(replay, &film, cfg);
    // What it was made from goes, and the film before it. One that the window is still
    // playing cannot; it goes with the next.
    for entry in std::fs::read_dir(&dir)?.flatten() {
        if made.is_err() || entry.path() != film {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    made.map(|()| film)
}

fn make_film(replay: &ReplaySnapshot, film: &Path, cfg: &AppConfig) -> Result<()> {
    let recorded = film.with_extension("recorded.mp4");
    let mux = mux_replay_to_mp4(replay, cfg.audio.track_kbps(), &recorded)?;
    let is_playable = mux.codec != VideoCodec::Hevc10Bit;
    if is_playable && mux.tracks.len() < 2 {
        return Ok(std::fs::rename(&recorded, film)?);
    }
    let ffmpeg = cfg.ffmpeg_path.as_deref();
    let mut picture = recorded.clone();
    if !is_playable {
        // The film that the editor makes for the same reason. It has no sound.
        picture = film.with_extension("picture.mp4");
        let never = AtomicBool::new(false);
        generate_preview_proxy(&recorded, &picture, mux.is_hdr, mux.hdr_stats.max_cll, ffmpeg, &never)?;
    }
    with_one_track(&picture, &recorded, mux.tracks.len(), film, &resolve_ffmpeg_binary(ffmpeg)?)
}

/// Puts the picture of one file and all the sound tracks of another, mixed, into `film`.
pub(super) fn with_one_track(
    picture: &Path,
    sound: &Path,
    tracks: usize,
    film: &Path,
    ffmpeg: &Path,
) -> Result<()> {
    // A track that sets in later gets silence before it, else it would be heard too early.
    let mut mix: String = (0..tracks)
        .map(|n| format!("[1:a:{n}]aresample=async=1:first_pts=0[{n}];"))
        .collect();
    mix.extend((0..tracks).map(|n| format!("[{n}]")));
    mix += &format!("amix=inputs={tracks}:duration=longest:normalize=0,alimiter=limit=0.95[mixed]");

    let (picture, sound, film) =
        (picture.to_string_lossy(), sound.to_string_lossy(), film.to_string_lossy());
    let mut args = vec!["-y", "-hide_banner", "-loglevel", "error", "-i", &picture, "-i", &sound];
    if tracks > 0 {
        args.extend(["-filter_complex", &mix, "-map", "[mixed]", "-c:a", "aac", "-b:a", "192k"]);
    }
    args.extend(["-map", "0:v:0", "-c:v", "copy", "-movflags", "+faststart", &film]);
    let args: Vec<String> = args.into_iter().map(String::from).collect();

    let hangs = AtomicBool::new(false);
    let (done, over) = bounded::<()>(0);
    thread::scope(|scope| {
        scope.spawn(|| {
            // An error is the end of the mix, which lets go of its side.
            if over.recv_timeout(LONGEST_MIX).is_err_and(|e| e.is_timeout()) {
                hangs.store(true, Ordering::Relaxed);
            }
        });
        let mixed = run_ffmpeg_with_progress_cancellable(ffmpeg, &args, 1.0, &hangs, &mut |_| {});
        drop(done);
        mixed
    })
    .context("The sound of the last seconds could not be mixed")
}
