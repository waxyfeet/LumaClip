//! Commands for jobs: see [`crate::jobs`].

use super::library::{in_background, with_catalogue};
use crate::jobs::{JobInfo, JobRequest};
use crate::*;

#[tauri::command]
pub(crate) async fn start_job(app: AppHandle, request: JobRequest) -> Result<JobInfo, String> {
    tokio::task::spawn_blocking(move || jobs::start(&app, request))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn stitch_clips(
    app: AppHandle,
    clip_ids: Vec<String>,
    title: Option<String>,
    allow_convert: Option<bool>,
    delete_originals: Option<bool>,
) -> Result<JobInfo, String> {
    if clip_ids.len() < 2 {
        return Err("Select at least 2 clips to stitch together.".into());
    }
    let request = JobRequest::StitchClips {
        clip_ids,
        title,
        allow_convert: allow_convert.unwrap_or(false),
        delete_originals: delete_originals.unwrap_or(false),
    };
    tokio::task::spawn_blocking(move || jobs::start(&app, request))
        .await
        .map_err(|e| e.to_string())?
}

/// Which of these clips can only be stitched by converting, whatever they are joined with:
/// those trimmed without re-encoding, which keep footage that is not shown. The window asks
/// this as it opens its stitch dialog, to offer the conversion there: without it the job would
/// refuse the clip and name a choice that the dialog never showed.
#[tauri::command]
pub(crate) async fn stitch_preflight(
    state: State<'_, StudioState>,
    clip_ids: Vec<String>,
) -> Result<Vec<String>, String> {
    clip_ids.iter().try_for_each(|id| validate_safe_id(id, "clip_id"))?;
    let files = with_catalogue(&state, move |db| {
        let mut files = Vec::with_capacity(clip_ids.len());
        for id in clip_ids {
            if let Some(clip) = db.get_clip(&id)? {
                files.push((id, clip.file_path));
            }
        }
        Ok(files)
    })
    .await?;
    in_background(move || Ok(only_by_converting(files))).await
}

/// A file that cannot be read is left out: the job says what is wrong with it.
fn only_by_converting(files: Vec<(String, std::path::PathBuf)>) -> Vec<String> {
    files
        .into_iter()
        .filter(|(_, file)| lumaclip_export::stitch::needs_convert_to_stitch(file).unwrap_or(false))
        .map(|(id, _)| id)
        .collect()
}

#[tauri::command]
pub(crate) async fn list_jobs(state: State<'_, StudioState>) -> Result<Vec<JobInfo>, String> {
    Ok(state.jobs.all())
}

#[tauri::command]
pub(crate) async fn cancel_job(state: State<'_, StudioState>, job_id: String) -> Result<(), String> {
    with_jobs(&state, job_id, |jobs, id| jobs.cancel(id)).await
}

/// The same request again, under the same id.
#[tauri::command]
pub(crate) async fn retry_job(state: State<'_, StudioState>, job_id: String) -> Result<JobInfo, String> {
    with_jobs(&state, job_id, |jobs, id| jobs.retry(id)).await
}

/// Takes a finished job off the list, with the copy that a failed post left behind.
#[tauri::command]
pub(crate) async fn dismiss_job(state: State<'_, StudioState>, job_id: String) -> Result<(), String> {
    with_jobs(&state, job_id, |jobs, id| jobs.dismiss(id)).await
}

/// Away from the threads that answer the window: some of it deletes files.
async fn with_jobs<T: Send + 'static>(
    state: &StudioState,
    job_id: String,
    act: impl FnOnce(&jobs::Jobs, &str) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    validate_safe_id(&job_id, "job_id")?;
    let jobs = Arc::clone(&state.jobs);
    tokio::task::spawn_blocking(move || act(&jobs, &job_id)).await.map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::only_by_converting;

    #[test]
    fn a_file_that_cannot_be_read_is_not_said_to_need_converting() {
        let gone = std::env::temp_dir().join("lumaclip-no-such-clip-to-stitch.mp4");
        let no_video = std::env::temp_dir().join(format!("lumaclip-not-a-video-{}.mp4", std::process::id()));
        std::fs::write(&no_video, b"not an mp4").unwrap();
        let asked = vec![("a".to_string(), gone), ("b".to_string(), no_video.clone())];
        let answer = only_by_converting(asked);
        let _ = std::fs::remove_file(&no_video);
        assert!(answer.is_empty(), "{answer:?}");
    }
}
