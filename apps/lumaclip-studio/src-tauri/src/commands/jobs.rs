//! Commands for jobs: see [`crate::jobs`].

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
