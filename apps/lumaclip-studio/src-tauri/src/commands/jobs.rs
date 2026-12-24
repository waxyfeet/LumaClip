//! Commands for jobs: see [`crate::jobs`].

use crate::jobs::{JobInfo, JobRequest, NOT_BUILT};
use crate::*;

#[tauri::command]
pub(crate) async fn start_job(app: AppHandle, request: JobRequest) -> Result<JobInfo, String> {
    tokio::task::spawn_blocking(move || jobs::start(&app, request))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn list_jobs(_state: State<'_, StudioState>) -> Result<Vec<JobInfo>, String> {
    Ok(Vec::new())
}

#[tauri::command]
pub(crate) async fn cancel_job(_state: State<'_, StudioState>, job_id: String) -> Result<(), String> {
    validate_safe_id(&job_id, "job_id")?;
    Err(NOT_BUILT.into())
}

/// The same request again, under the same id.
#[tauri::command]
pub(crate) async fn retry_job(_app: AppHandle, job_id: String) -> Result<JobInfo, String> {
    validate_safe_id(&job_id, "job_id")?;
    Err(NOT_BUILT.into())
}

/// Takes a finished job off the list, with the copy that a failed post left behind.
#[tauri::command]
pub(crate) async fn dismiss_job(_state: State<'_, StudioState>, job_id: String) -> Result<(), String> {
    validate_safe_id(&job_id, "job_id")?;
    Err(NOT_BUILT.into())
}
