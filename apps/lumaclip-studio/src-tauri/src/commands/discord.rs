//! Commands for posting to a Discord channel.

use crate::*;

#[tauri::command]
pub(crate) async fn save_discord_webhook(
    state: State<'_, StudioState>,
    name: String,
    webhook_url: String,
) -> Result<DiscordWebhookTarget, String> {
    let webhook_url = webhook_url.trim().to_string();
    validate_discord_webhook_url(&webhook_url).map_err(|e| format!("{e:#}"))?;
    let mut cfg = load_config_for(&state.paths)?;
    let id = Uuid::new_v4().to_string();
    save_secret(&format!("discord_webhook_{id}"), &webhook_url).map_err(|e| format!("{e:#}"))?;
    let target = DiscordWebhookTarget {
        id,
        name: name.trim().to_string(),
        has_secret: true,
    };
    cfg.upload.discord_webhooks.push(target.clone());
    if let Err(e) = state.recorder.update_config(cfg) {
        let _ = delete_secret(&format!("discord_webhook_{}", target.id));
        return Err(format!("{e:#}"));
    }
    Ok(target)
}

#[tauri::command]
pub(crate) async fn delete_discord_webhook(state: State<'_, StudioState>, id: String) -> Result<(), String> {
    validate_safe_id(&id, "webhook_id")?;
    let mut cfg = load_config_for(&state.paths)?;
    cfg.upload.discord_webhooks.retain(|w| w.id != id);
    let _ = delete_secret(&format!("discord_webhook_{id}"));
    state
        .recorder
        .update_config(cfg)
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub(crate) async fn share_to_discord_webhook(
    state: State<'_, StudioState>,
    clip_id: String,
    webhook_id: String,
    file_path: String,
    caption: String,
) -> Result<String, String> {
    validate_safe_id(&clip_id, "clip_id")?;
    validate_safe_id(&webhook_id, "webhook_id")?;
    let cfg = load_config_for(&state.paths)?;
    let clip = {
        let db = state.db.lock().map_err(|_| "Catalog lock poisoned".to_string())?;
        db.get_clip(&clip_id).map_err(|e| format!("{e:#}"))?
    };
    let validated_path =
        validate_allowed_file_path(&file_path, clip.as_ref(), &cfg, &state.paths)?;

    let url = load_secret(&format!("discord_webhook_{webhook_id}"))
        .map_err(|e| format!("{e:#}"))?
        .ok_or_else(|| "Webhook secret not found in Windows Credential Manager".to_string())?;
    // Run the upload as its own task so "Cancel" really stops it: posting a clip is exactly
    // the kind of action a user must be able to abort.
    let task = tokio::spawn(async move {
        upload_to_discord_webhook(&url, &validated_path, &caption).await
    });
    *state.active_upload_abort.lock().await = Some(task.abort_handle());
    let joined = task.await;
    *state.active_upload_abort.lock().await = None;
    let res = match joined {
        Ok(upload) => upload.map_err(|e| format!("{e:#}"))?,
        Err(join_err) if join_err.is_cancelled() => {
            return Err("Discord upload cancelled".into());
        }
        Err(join_err) => return Err(join_err.to_string()),
    };
    let link = res.attachment_url.unwrap_or(res.message_id);
    if let Ok(db) = state.db.lock() {
        let _ = db.add_upload_record(&clip_id, "discord", &link);
    }
    Ok(link)
}
