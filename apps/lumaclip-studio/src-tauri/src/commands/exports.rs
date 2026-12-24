//! Commands that write a video file from a clip.

use crate::*;

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct StudioExportPayload {
    pub(crate) clip_id: String,
    pub(crate) start_ms: u64,
    pub(crate) end_ms: u64,
    pub(crate) tracks: Vec<TrackMixSetting>,
    pub(crate) mode: ExportMode,
    pub(crate) normalize_loudness: bool,
    pub(crate) delete_original: bool,
    pub(crate) output_filename: Option<String>,
    #[serde(default)]
    pub(crate) edits: EditOptions,
    /// The Export tab's quality, codec, size and frame-rate choices for an SDR export.
    #[serde(default)]
    pub(crate) output: Option<OutputOptions>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct SaveTrimmedPayload {
    pub(crate) clip_id: String,
    pub(crate) start_ms: u64,
    pub(crate) end_ms: u64,
    pub(crate) tracks: Vec<TrackMixSetting>,
    #[serde(default)]
    pub(crate) edits: EditOptions,
    pub(crate) tonemap: ToneMapParams,
    pub(crate) keep_hdr: bool,
}

/// Releases the export-cancel slot only if it still belongs to this job. A job that was
/// cancelled and finishes late must not wipe the flag of the job that replaced it.
pub(crate) fn release_export_slot(state: &StudioState, own_flag: &Arc<AtomicBool>) {
    if let Ok(mut active) = state.active_export_cancel.lock() {
        if active.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, own_flag)) {
            *active = None;
        }
    }
}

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

#[tauri::command]
pub(crate) async fn export_clip(
    app: AppHandle,
    state: State<'_, StudioState>,
    payload: StudioExportPayload,
) -> Result<ExportResult, String> {
    validate_safe_id(&payload.clip_id, "clip_id")?;
    let safe_override_name = payload
        .output_filename
        .as_deref()
        .map(validate_output_filename)
        .transpose()?;

    let paths = state.paths.clone();
    let cfg = load_config_for(&paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&payload.clip_id)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| "Clip not found".to_string())?
    };

    if payload.delete_original && clip.starred {
        // Starring is the app's protection against deletion everywhere else.
        return Err(
            "This clip is starred, so it will not be deleted after export. Unstar it first, or untick \"Delete Raw Replay After Export\"."
                .into(),
        );
    }

    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let mut active = state
            .active_export_cancel
            .lock()
            .map_err(|_| "Export cancel lock poisoned".to_string())?;
        if let Some(prev) = active.replace(Arc::clone(&cancel_flag)) {
            prev.store(true, Ordering::Relaxed);
        }
    }

    let cancel_for_blocking = Arc::clone(&cancel_flag);
    let clip_for_blocking = clip.clone();
    let paths_for_blocking = paths.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<ExportResult, String> {
        let out_dir = resolve_storage_layout(&cfg.buffer.clips_dir).exports_dir;
        let _ = std::fs::create_dir_all(&out_dir);
        let suffix: std::borrow::Cow<'static, str> = match &payload.mode {
            ExportMode::LosslessHdr => std::borrow::Cow::Borrowed("trimmed_hdr"),
            ExportMode::GpuToneMapSdr { .. } => std::borrow::Cow::Borrowed("sdr"),
            ExportMode::DiscordAutoFit { limit_mb, .. } => {
                std::borrow::Cow::Owned(format!("discord_{limit_mb}mb"))
            }
        };
        let output_path = match safe_override_name {
            Some(name) => out_dir.join(name),
            None => {
                let stem = clip_for_blocking
                    .file_path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| clip_for_blocking.id.clone());
                unique_export_path(&out_dir, &format!("{stem}_{suffix}.mp4"))
            }
        };

        let req = ExportRequest {
            input_path: clip_for_blocking.file_path.clone(),
            output_path,
            start_ms: payload.start_ms,
            end_ms: payload.end_ms,
            src_width: clip_for_blocking.width,
            src_height: clip_for_blocking.height,
            src_fps: clip_for_blocking.fps,
            src_is_hdr: clip_for_blocking.is_hdr,
            src_max_cll: clip_for_blocking.hdr_stats.max_cll,
            tracks: payload.tracks,
            mode: payload.mode,
            normalize_loudness: payload.normalize_loudness,
            ffmpeg_override: cfg.ffmpeg_path.clone(),
            edits: payload.edits,
            supports_av1_hw: cached_supports_av1_hw(),
            preserve_audio_tracks: false,
            output: payload.output,
            replaces_original: payload.delete_original,
            src_video: None,
        };

        let result = run_export_cancellable(&req, &cancel_for_blocking, |p| {
            let _ = app.emit("export-progress", p);
        })
        .map_err(|e| format!("{e:#}"))?;
        if let Some(notice) = result.tonemap_fallback_notice() {
            let _ = app.emit("export-notice", notice);
        }

        // After a CPU tone-map fallback the export does not look like what the user was
        // shown. The original is their only way to redo it, so it is kept.
        if payload.delete_original && !result.tonemap_cpu_fallback {
            delete_original_after_trim(&clip_for_blocking.file_path)
                .map_err(|e| format!("Failed to delete original clip file: {e:#}"))?;
            if let Some(ref thumb) = clip_for_blocking.thumbnail_path {
                if thumb.exists() {
                    let _ = std::fs::remove_file(thumb);
                }
            }
            let _ =
                std::fs::remove_dir_all(paths_for_blocking.previews_dir.join(&clip_for_blocking.id));
        }

        Ok(result)
    })
    .await
    .map_err(|e| e.to_string())?;

    release_export_slot(&state, &cancel_flag);

    let export_res = result?;
    if payload.delete_original && !export_res.tonemap_cpu_fallback {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.delete_clip(&clip.id, false)
            .map_err(|e| format!("Failed to remove original clip from catalog: {e:#}"))?;
    }

    Ok(export_res)
}

#[tauri::command]
pub(crate) async fn save_trimmed_clip(
    app: AppHandle,
    state: State<'_, StudioState>,
    payload: SaveTrimmedPayload,
) -> Result<ClipRecord, String> {
    validate_safe_id(&payload.clip_id, "clip_id")?;
    let paths = state.paths.clone();
    let cfg = load_config_for(&paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&payload.clip_id)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| "Clip not found".to_string())?
    };

    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let mut active = state
            .active_export_cancel
            .lock()
            .map_err(|_| "Export cancel lock poisoned".to_string())?;
        if let Some(prev) = active.replace(Arc::clone(&cancel_flag)) {
            prev.store(true, Ordering::Relaxed);
        }
    }

    let kept_segments =
        compute_kept_segments_ms(payload.start_ms, payload.end_ms, &payload.edits.cut_ranges);
    if kept_segments.is_empty() {
        return Err("All footage inside the selection was snipped out".into());
    }
    let (out_w, out_h) = payload
        .edits
        .crop
        .as_ref()
        .and_then(|c| compute_crop_rect(clip.width, clip.height, c))
        .map(|(w, h, _, _)| (w, h))
        .unwrap_or((clip.width, clip.height));

    let new_id = Uuid::new_v4().to_string();
    let short_id = &new_id[..8];
    let clips_dir = resolve_storage_layout(&cfg.buffer.clips_dir).clips_dir;
    let _ = std::fs::create_dir_all(&clips_dir);
    let stem = clip
        .file_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| clip.id.clone());
    let output_path = clips_dir.join(format!("{stem}_trim_{short_id}.mp4"));

    let out_is_hdr = clip.is_hdr && payload.keep_hdr;
    let mode = if !clip.is_hdr || payload.keep_hdr {
        ExportMode::LosslessHdr
    } else {
        ExportMode::GpuToneMapSdr {
            tonemap: payload.tonemap,
            use_av1: false,
        }
    };

    // A Library clip keeps its lanes separate so the mixer still works when it is reopened.
    let new_tracks = library_audio_tracks(&clip.tracks, &payload.tracks);
    let req = ExportRequest {
        input_path: clip.file_path.clone(),
        output_path: output_path.clone(),
        start_ms: payload.start_ms,
        end_ms: payload.end_ms,
        src_width: clip.width,
        src_height: clip.height,
        src_fps: clip.fps,
        src_is_hdr: clip.is_hdr,
        src_max_cll: clip.hdr_stats.max_cll,
        tracks: payload.tracks,
        mode,
        // The lanes are kept as they are: loudness normalisation belongs to exports.
        normalize_loudness: false,
        ffmpeg_override: cfg.ffmpeg_path.clone(),
        edits: payload.edits,
        supports_av1_hw: cached_supports_av1_hw(),
        preserve_audio_tracks: true,
        // A clip that stays in the Library is not given the Export tab's choices.
        output: None,
        replaces_original: false,
        src_video: None,
    };

    let cancel_for_blocking = Arc::clone(&cancel_flag);
    let moment = clip.moment();
    let thumb_path = paths.thumbnails_dir.join(format!("{new_id}.webp"));
    let ffmpeg_override = cfg.ffmpeg_path.clone();
    let max_cll = clip.hdr_stats.max_cll;
    let res = tokio::task::spawn_blocking(move || -> Result<(ExportResult, bool), String> {
        let exp = run_export_cancellable(&req, &cancel_for_blocking, |p| {
            let _ = app.emit("export-progress", p);
        })
        .map_err(|e| format!("{e:#}"))?;
        if let Some(notice) = exp.tonemap_fallback_notice() {
            let _ = app.emit("export-notice", notice);
        }
        let thumb_ok = generate_tonemapped_thumbnail(
            &exp.output_path,
            &thumb_path,
            exp.map_source_ms(moment).unwrap_or(exp.duration_ms / 2),
            out_is_hdr,
            max_cll,
            ffmpeg_override.as_deref(),
        )
        .is_ok();
        Ok((exp, thumb_ok))
    })
    .await
    .map_err(|e| e.to_string())?;

    release_export_slot(&state, &cancel_flag);

    let (exp, thumb_ok) = res?;
    let new_markers = remap_markers(&clip.markers, &exp);
    let new_nit_timeline = if out_is_hdr {
        remap_nit_timeline(&clip.nit_timeline, &exp)
    } else {
        Vec::new()
    };
    let new_codec = exported_library_codec(clip.codec, &exp, || {
        probed_codec_name(&exp.output_path, cfg.ffmpeg_path.as_deref())
    });

    let new_clip = ClipRecord {
        id: new_id.clone(),
        title: format!("{} (Trim)", clip.title),
        game_name: clip.game_name.clone(),
        game_exe: clip.game_exe.clone(),
        file_path: exp.output_path,
        thumbnail_path: thumb_ok.then(|| paths.thumbnails_dir.join(format!("{new_id}.webp"))),
        created_at: chrono::Utc::now(),
        // The real duration of the written file: a stream-copied trim starts on a keyframe and
        // can be longer than the selection.
        duration_ms: exp.duration_ms,
        width: out_w,
        height: out_h,
        fps: clip.fps,
        codec: new_codec,
        is_hdr: out_is_hdr,
        hdr_stats: clip.hdr_stats,
        mastering_display: if out_is_hdr {
            clip.mastering_display
        } else {
            None
        },
        file_size_bytes: exp.file_size_bytes,
        starred: clip.starred,
        tracks: new_tracks,
        markers: new_markers,
        nit_timeline: new_nit_timeline,
        recorded_at: Some(clip.happened_at()),
        origin: ClipOrigin::Edit,
        source_id: Some(clip.id.clone()),
        sdr_white_nits: clip.sdr_white_nits,
        ..Default::default()
    };

    let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
    db.insert_clip(&new_clip).map_err(|e| format!("{e:#}"))?;
    Ok(new_clip)
}

#[tauri::command]
pub(crate) async fn overwrite_original_clip(
    app: AppHandle,
    state: State<'_, StudioState>,
    payload: SaveTrimmedPayload,
) -> Result<ClipRecord, String> {
    validate_safe_id(&payload.clip_id, "clip_id")?;
    let paths = state.paths.clone();
    let cfg = load_config_for(&paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&payload.clip_id)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| "Clip not found".to_string())?
    };

    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let mut active = state
            .active_export_cancel
            .lock()
            .map_err(|_| "Export cancel lock poisoned".to_string())?;
        if let Some(prev) = active.replace(Arc::clone(&cancel_flag)) {
            prev.store(true, Ordering::Relaxed);
        }
    }

    let kept_segments =
        compute_kept_segments_ms(payload.start_ms, payload.end_ms, &payload.edits.cut_ranges);
    if kept_segments.is_empty() {
        return Err("All footage inside the selection was snipped out".into());
    }
    let (out_w, out_h) = payload
        .edits
        .crop
        .as_ref()
        .and_then(|c| compute_crop_rect(clip.width, clip.height, c))
        .map(|(w, h, _, _)| (w, h))
        .unwrap_or((clip.width, clip.height));

    let parent_dir = clip.file_path.parent().unwrap_or(&cfg.buffer.clips_dir);
    let tmp_dest = parent_dir.join(format!(".overwrite_{}.mp4", Uuid::new_v4().simple()));

    // Overwriting replaces the only copy of the recording, so it never degrades it: the HDR
    // master stays HDR (the Export tab's "Keep HDR" toggle and loudness normalisation are
    // export-only choices and are deliberately ignored here) and unmuted lanes stay separate.
    let out_is_hdr = clip.is_hdr;
    let mode = ExportMode::LosslessHdr;
    let new_tracks = library_audio_tracks(&clip.tracks, &payload.tracks);
    let req = ExportRequest {
        input_path: clip.file_path.clone(),
        output_path: tmp_dest.clone(),
        start_ms: payload.start_ms,
        end_ms: payload.end_ms,
        src_width: clip.width,
        src_height: clip.height,
        src_fps: clip.fps,
        src_is_hdr: clip.is_hdr,
        src_max_cll: clip.hdr_stats.max_cll,
        tracks: payload.tracks,
        mode,
        normalize_loudness: false,
        ffmpeg_override: cfg.ffmpeg_path.clone(),
        edits: payload.edits,
        supports_av1_hw: cached_supports_av1_hw(),
        preserve_audio_tracks: true,
        // A clip that stays in the Library is not given the Export tab's choices.
        output: None,
        replaces_original: true,
        src_video: None,
    };

    let cancel_for_blocking = Arc::clone(&cancel_flag);
    let moment = clip.moment();
    let orig_path = clip.file_path.clone();
    let preview_dir = paths.previews_dir.join(&clip.id);
    let thumb_path = paths.thumbnails_dir.join(format!("{}.webp", clip.id));
    let ffmpeg_override = cfg.ffmpeg_path.clone();
    let max_cll = clip.hdr_stats.max_cll;

    let res = tokio::task::spawn_blocking(move || -> Result<(ExportResult, bool), String> {
        let exp = run_export_cancellable(&req, &cancel_for_blocking, |p| {
            let _ = app.emit("export-progress", p);
        })
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp_dest);
            format!("{e:#}")
        })?;

        // Never delete the original before the replacement is in place: swap with rollback so
        // a locked file or a failed move leaves the recording exactly as it was.
        replace_file_with_rollback(&tmp_dest, &orig_path).map_err(|e| {
            if orig_path.exists() {
                let _ = std::fs::remove_file(&tmp_dest);
                format!(
                    "Could not replace the original clip, so it was left unchanged (close any external player that has it open): {e:#}"
                )
            } else {
                // Extremely unlikely double failure: the original is parked next to its old
                // location (see the error text). Keep the new file too; delete nothing.
                format!(
                    "Could not finish replacing the original clip: {e:#}. The edited version is at {}.",
                    tmp_dest.display()
                )
            }
        })?;

        let _ = std::fs::remove_dir_all(&preview_dir);
        let thumb_ok = generate_tonemapped_thumbnail(
            &orig_path,
            &thumb_path,
            exp.map_source_ms(moment).unwrap_or(exp.duration_ms / 2),
            out_is_hdr,
            max_cll,
            ffmpeg_override.as_deref(),
        )
        .is_ok();

        Ok((exp, thumb_ok))
    })
    .await
    .map_err(|e| e.to_string())?;

    release_export_slot(&state, &cancel_flag);

    let (exp, thumb_ok) = res?;
    let new_markers = remap_markers(&clip.markers, &exp);
    let new_nit_timeline = remap_nit_timeline(&clip.nit_timeline, &exp);
    let new_codec = exported_library_codec(clip.codec, &exp, || {
        probed_codec_name(&clip.file_path, cfg.ffmpeg_path.as_deref())
    });
    let final_thumb = thumb_ok.then(|| paths.thumbnails_dir.join(format!("{}.webp", clip.id)));

    let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
    db.update_clip_after_overwrite(
        &clip.id,
        &ClipOverwriteUpdate {
            duration_ms: exp.duration_ms,
            width: out_w,
            height: out_h,
            codec: new_codec,
            is_hdr: out_is_hdr,
            file_size_bytes: exp.file_size_bytes,
            tracks: &new_tracks,
            markers: &new_markers,
            nit_timeline: &new_nit_timeline,
            thumbnail_path: final_thumb.as_deref(),
        },
    )
    .map_err(|e| format!("{e:#}"))?;
    let updated = db
        .get_clip(&clip.id)
        .map_err(|e| format!("{e:#}"))?
        .ok_or_else(|| "Clip disappeared after overwrite".to_string())?;
    Ok(updated)
}

/// What [`shrink_clip`] did.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ShrinkClipOutcome {
    pub(crate) clip: ClipRecord,
    /// `false`: the recording was left exactly as it was; `note` says why.
    pub(crate) shrunk: bool,
    pub(crate) note: Option<String>,
    pub(crate) before_bytes: u64,
    pub(crate) after_bytes: u64,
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

/// Replaces a recording with a more compressed copy of itself: the whole clip, same length,
/// picture size, frame times, HDR and sound streams. Edits open in the editor play no part.
/// The recording is only replaced once the copy has been checked against it, and is left
/// alone when the copy would not be meaningfully smaller.
#[tauri::command]
pub(crate) async fn shrink_clip(
    app: AppHandle,
    state: State<'_, StudioState>,
    clip_id: String,
    strength: ShrinkStrength,
) -> Result<ShrinkClipOutcome, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let paths = state.paths.clone();
    let cfg = load_config_for(&paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&clip_id)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| "Clip not found".to_string())?
    };
    let parent_dir = clip.file_path.parent().unwrap_or(&cfg.buffer.clips_dir);
    let tmp_dest = parent_dir.join(format!(".shrink_{}.mp4", Uuid::new_v4().simple()));
    let req = ShrinkRequest {
        input_path: clip.file_path.clone(),
        output_path: tmp_dest.clone(),
        strength,
        src_is_hdr: clip.is_hdr,
        src_fps: clip.fps,
        supports_av1_hw: cached_supports_av1_hw(),
        ffmpeg_override: cfg.ffmpeg_path.clone(),
    };

    let cancel_flag = Arc::new(AtomicBool::new(false));
    {
        let mut active = state
            .active_export_cancel
            .lock()
            .map_err(|_| "Export cancel lock poisoned".to_string())?;
        if let Some(prev) = active.replace(Arc::clone(&cancel_flag)) {
            prev.store(true, Ordering::Relaxed);
        }
    }

    let cancel_for_blocking = Arc::clone(&cancel_flag);
    let orig_path = clip.file_path.clone();
    let preview_dir = paths.previews_dir.join(&clip.id);
    let res = tokio::task::spawn_blocking(move || {
        let shrunk = run_shrink_cancellable(&req, &cancel_for_blocking, |p| {
            let _ = app.emit("export-progress", p);
        })
        .map_err(|e| format!("{e:#}"))?;
        if !shrunk.written {
            return Ok(shrunk);
        }
        // Last chance to back out: from here on the recording is replaced.
        if cancel_for_blocking.load(Ordering::Relaxed) {
            let _ = std::fs::remove_file(&tmp_dest);
            return Err("Export cancelled".to_string());
        }
        // Never delete the recording before its replacement is in place: swap with rollback,
        // so a locked file or a failed move leaves it exactly as it was.
        replace_file_with_rollback(&tmp_dest, &orig_path).map_err(|e| {
            if orig_path.exists() {
                let _ = std::fs::remove_file(&tmp_dest);
                format!(
                    "Could not replace the recording, so it was left unchanged (close any external player that has it open): {e:#}"
                )
            } else {
                // Extremely unlikely double failure: the recording is parked next to its old
                // location (see the error text). Keep the new file too; delete nothing.
                format!(
                    "Could not finish replacing the recording: {e:#}. The shrunk copy is at {}.",
                    tmp_dest.display()
                )
            }
        })?;
        // Previews were made from the file as it was; they are made again when needed.
        let _ = std::fs::remove_dir_all(&preview_dir);
        Ok::<_, String>(shrunk)
    })
    .await
    .map_err(|e| e.to_string());

    release_export_slot(&state, &cancel_flag);
    let shrunk = res??;

    if !shrunk.written {
        return Ok(ShrinkClipOutcome {
            before_bytes: shrunk.source_bytes,
            after_bytes: shrunk.source_bytes,
            shrunk: false,
            note: shrunk.note,
            clip,
        });
    }
    let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
    // Only the size and the codec changed: the rest of the row (length, markers, brightness
    // timeline, thumbnail) is not written, so nothing saved to it meanwhile is undone.
    db.update_clip_after_shrink(
        &clip.id,
        shrunk.file_size_bytes,
        library_codec_of_encoder(&shrunk.video_encoder, clip.codec),
    )
    .map_err(|e| {
        format!("The recording was shrunk, but the Library could not be updated and still shows its old size: {e:#}")
    })?;
    let updated = db
        .get_clip(&clip.id)
        .map_err(|e| format!("{e:#}"))?
        .ok_or_else(|| "Clip disappeared after shrinking".to_string())?;
    Ok(ShrinkClipOutcome {
        clip: updated,
        shrunk: true,
        note: shrunk.note,
        before_bytes: shrunk.source_bytes,
        after_bytes: shrunk.file_size_bytes,
    })
}

#[tauri::command]
pub(crate) async fn cancel_active_job(state: State<'_, StudioState>) -> Result<(), String> {
    if let Ok(mut active_export) = state.active_export_cancel.lock() {
        if let Some(flag) = active_export.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }
    let mut active_upload = state.active_upload_abort.lock().await;
    if let Some(handle) = active_upload.take() {
        handle.abort();
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn preview_discord_fit_plan(
    state: State<'_, StudioState>,
    clip_id: String,
    start_ms: u64,
    end_ms: u64,
    limit_mb: u32,
    use_av1: bool,
    edits: Option<EditOptions>,
) -> Result<DiscordFitPlan, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    let db_arc = Arc::clone(&state.db);
    tokio::task::spawn_blocking(move || -> Result<DiscordFitPlan, String> {
        let clip = {
            let db = db_arc.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
            db.get_clip(&clip_id)
                .map_err(|e| format!("{e:#}"))?
                .ok_or_else(|| "Clip not found".to_string())?
        };
        let ed = edits.unwrap_or_default();
        let kept = compute_kept_segments_ms(start_ms, end_ms, &ed.cut_ranges);
        let kept_ms: u64 = if kept.is_empty() {
            end_ms.saturating_sub(start_ms)
        } else {
            kept.iter().map(|&(s, e)| e - s).sum()
        };
        let speed = ed.speed.clamp(0.5, 2.0) as f64;
        let duration_secs = ((kept_ms as f64 / 1000.0) / speed).max(0.5);
        let (eff_w, eff_h) = ed
            .crop
            .as_ref()
            .and_then(|c| compute_crop_rect(clip.width, clip.height, c))
            .map(|(w, h, _, _)| (w, h))
            .unwrap_or((clip.width, clip.height));

        Ok(compute_discord_fit_plan(
            limit_mb,
            duration_secs,
            eff_w,
            eff_h,
            clip.fps,
            use_av1 && cached_supports_av1_hw(),
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn copy_exported_file_to_clipboard(
    state: State<'_, StudioState>,
    file_path: String,
) -> Result<(), String> {
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let cfg = load_config_for(&paths)?;
        let validated = validate_allowed_file_path(&file_path, None, &cfg, &paths)?;
        copy_file_to_clipboard(&validated).map_err(|e| format!("{e:#}"))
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
    let paths = state.paths.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let cfg = load_config_for(&paths)?;
        let canonical = validate_allowed_file_path(&path, None, &cfg, &paths)?;
        let raw_str = canonical.to_string_lossy();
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
    })
    .await
    .map_err(|e| e.to_string())?
}
