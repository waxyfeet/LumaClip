//! What becomes of a clip's sound, pins and codec in a new file, and commands for files that
//! are finished. Making them is a job: see [`crate::jobs`].

use crate::*;

/// Catalog metadata for the audio streams written by an export that keeps lanes separate
/// (`preserve_audio_tracks`): one stream per unmuted lane, in mixer order, re-indexed from 0.
pub(crate) fn library_audio_tracks(src: &[AudioTrackMeta], mix: &[TrackMixSetting]) -> Vec<AudioTrackMeta> {
    mix.iter()
        .filter(|t| !t.muted && t.gain > 0.001)
        .enumerate()
        .map(|(out_idx, t)| AudioTrackMeta {
            index: out_idx as u8,
            name: src
                .iter()
                .find(|s| s.index == t.track_index)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| format!("Audio {}", out_idx + 1)),
            sample_rate: 48_000,
            channels: 2,
        })
        .collect()
}

/// Moves highlight markers onto the timeline of an exported file, dropping the ones whose
/// moment was trimmed or snipped out.
pub(crate) fn remap_markers(markers: &[HighlightMarker], exp: &ExportResult) -> Vec<HighlightMarker> {
    markers
        .iter()
        .filter_map(|m| {
            exp.map_source_ms(m.timestamp_ms).map(|ts| HighlightMarker {
                timestamp_ms: ts.min(exp.duration_ms),
                ..m.clone()
            })
        })
        .collect()
}

/// Same as [`remap_markers`] for the 1 Hz HDR luminance timeline.
pub(crate) fn remap_nit_timeline(samples: &[PerSecondNitSample], exp: &ExportResult) -> Vec<PerSecondNitSample> {
    let mut out: Vec<PerSecondNitSample> = Vec::with_capacity(samples.len());
    for s in samples {
        let Some(ms) = exp.map_source_ms(s.sec_offset as u64 * 1000) else {
            continue;
        };
        let sec = ((ms + 500) / 1000) as u32;
        if out.last().is_some_and(|prev| prev.sec_offset >= sec) {
            continue;
        }
        out.push(PerSecondNitSample { sec_offset: sec, ..*s });
    }
    out
}

/// Codec the catalog should record for a Library clip produced by `run_export`: the one
/// of the encoder that wrote the file. For a stream copy, or an encoder this build does
/// not know, the written file is asked (`probed`: FFmpeg's name for its video codec),
/// because the source's label can be wrong for a clip from an earlier version, and a
/// label written here is never corrected later. Only if that fails: what the source says.
pub(crate) fn exported_library_codec(
    src: ClipCodec,
    exp: &ExportResult,
    probed: impl FnOnce() -> Option<String>,
) -> ClipCodec {
    match exp.video_encoder.as_deref() {
        Some("av1_nvenc") => ClipCodec::Av110Bit,
        Some("hevc_nvenc") => ClipCodec::Hevc10Bit,
        Some("h264_nvenc") => ClipCodec::H264,
        _ => probed()
            .and_then(|name| ClipCodec::from_ffmpeg_name(&name))
            .unwrap_or(src),
    }
}

/// FFmpeg's name for the video codec of `file`, for [`exported_library_codec`].
pub(crate) fn probed_codec_name(file: &Path, ffmpeg_override: Option<&Path>) -> Option<String> {
    let ffmpeg = resolve_ffmpeg_binary(ffmpeg_override).ok()?;
    probe_video_codec_name(&ffmpeg, file)
}

/// The catalogue's codec for a file written by `encoder`.
pub(crate) fn library_codec_of_encoder(encoder: &str, fallback: ClipCodec) -> ClipCodec {
    match encoder {
        "av1_nvenc" => ClipCodec::Av110Bit,
        "hevc_nvenc" => ClipCodec::Hevc10Bit,
        "h264_nvenc" => ClipCodec::H264,
        _ => fallback,
    }
}

/// Tells which files the window may have shown or copied: those in LumaClip's folders, those
/// that a clip stands for wherever they are, and those that a job of this run has made.
struct KnownFiles {
    paths: LumaClipPaths,
    db: Arc<Mutex<ClipCatalog>>,
    jobs: Arc<jobs::Jobs>,
}

impl KnownFiles {
    fn of(state: &StudioState) -> Self {
        Self { paths: state.paths.clone(), db: Arc::clone(&state.db), jobs: Arc::clone(&state.jobs) }
    }

    fn check(&self, file: &str) -> Result<PathBuf, String> {
        let path = Path::new(file);
        let is_listed = || self.db.lock().is_ok_and(|db| db.is_listed(path).unwrap_or(false));
        if self.jobs.has_made(path) || is_listed() {
            return existing_file(file);
        }
        validate_allowed_file_path(file, &load_config_for(&self.paths)?, &self.paths)
    }
}

/// Finished files on the clipboard: one paste sends them all.
#[tauri::command]
pub(crate) async fn copy_exported_file_to_clipboard(
    state: State<'_, StudioState>,
    file_paths: Vec<String>,
) -> Result<(), String> {
    let known = KnownFiles::of(&state);
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let files: Vec<PathBuf> = file_paths.iter().map(|file| known.check(file)).collect::<Result<_, _>>()?;
        let files: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
        lumaclip_export::copy_files_to_clipboard(&files).map_err(|e| {
            tracing::warn!("Files did not get onto the clipboard: {e:#}");
            "Another program is using the clipboard. Try again.".to_string()
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Whether this GPU can encode AV1 (the editor hides the AV1 option otherwise).
#[tauri::command]
pub(crate) async fn supports_av1_export() -> Result<bool, String> {
    tokio::task::spawn_blocking(cached_supports_av1_hw)
        .await
        .map_err(|e| e.to_string())
}

pub(crate) fn cached_supports_av1_hw() -> bool {
    static AV1_HW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AV1_HW.get_or_init(|| {
        probe_system_hardware()
            .map(|hw| hw.supports_av1_10bit)
            .unwrap_or(false)
    })
}

#[tauri::command]
pub(crate) async fn open_youtube_studio() -> Result<(), String> {
    tokio::task::spawn_blocking(|| {
        open_url_shell("https://studio.youtube.com/channel/UC/videos/upload?d=ud")
            .map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn reveal_exported_file(
    state: State<'_, StudioState>,
    path: String,
) -> Result<(), String> {
    let known = KnownFiles::of(&state);
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        show_in_explorer(&known.check(&path)?)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Opens the folder of a file, with the file selected.
pub(crate) fn show_in_explorer(file: &Path) -> Result<(), String> {
    let raw_str = file.to_string_lossy();
    let clean = if let Some(unc) = raw_str.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(local) = raw_str.strip_prefix(r"\\?\") {
        local.to_string()
    } else {
        raw_str.into_owned()
    };
    let select_arg = format!("/select,\"{clean}\"");
    let wide_exe: Vec<u16> = "explorer.exe".encode_utf16().chain(std::iter::once(0)).collect();
    let wide_arg: Vec<u16> = select_arg.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let res = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide_exe.as_ptr()),
            PCWSTR(wide_arg.as_ptr()),
            None,
            SW_SHOWNORMAL,
        );
        if (res.0 as isize) <= 32 {
            return Err(format!("explorer.exe failed with code {}", res.0 as isize));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clip_is_shown_wherever_it_is_and_nothing_else_outside_of_our_folders() {
        let root = std::env::temp_dir().join(format!("lumaclip_known_{}", Uuid::new_v4()));
        let paths = LumaClipPaths {
            config_dir: root.clone(),
            data_dir: root.clone(),
            cache_dir: root.clone(),
            default_clips_dir: root.join("LumaClip"),
            config_file: root.join("config.toml"),
            db_file: root.join("clips.db"),
            ring_file: root.join("ring.luma"),
            thumbnails_dir: root.join("pictures"),
            previews_dir: root.join("previews"),
        };
        let exports = resolve_storage_layout(&paths.default_clips_dir).exports_dir;
        let earlier_folder = root.join("earlier");
        for dir in [&exports, &earlier_folder] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let file = |path: PathBuf| {
            std::fs::write(&path, "video").unwrap();
            path.to_string_lossy().into_owned()
        };
        let (clip, holiday) = (file(earlier_folder.join("clip.mp4")), file(earlier_folder.join("holiday.mp4")));
        let made = file(exports.join("clip.mp4"));
        let db = ClipCatalog::open(&paths.db_file).unwrap();
        db.insert_clip(&ClipRecord { id: "a".into(), file_path: PathBuf::from(&clip), ..Default::default() }).unwrap();
        let known = KnownFiles { paths, db: Arc::new(Mutex::new(db)), jobs: Arc::default() };

        assert_eq!(known.check(&clip).unwrap(), std::fs::canonicalize(&clip).unwrap());
        assert_eq!(known.check(&made).unwrap(), std::fs::canonicalize(&made).unwrap());
        assert!(known.check(&holiday).unwrap_err().ends_with("is not one of LumaClip's files."));
        std::fs::remove_file(&clip).unwrap();
        assert!(known.check(&clip).unwrap_err().starts_with("This file is not there any more"));
        drop(known);
        let _ = std::fs::remove_dir_all(&root);
    }
}
