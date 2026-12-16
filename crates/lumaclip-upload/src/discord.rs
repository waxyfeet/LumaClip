use anyhow::{anyhow, Context, Result};
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscordUploadResult {
    pub message_id: String,
    pub attachment_url: Option<String>,
}

/// Uploads a size-fitted `.mp4` clip directly to a user-configured Discord Webhook URL
/// using streaming file I/O (zero full-file RAM buffer).
pub async fn upload_to_discord_webhook(
    webhook_url: &str,
    file_path: &Path,
    caption: &str,
) -> Result<DiscordUploadResult> {
    let file_name = file_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "lumaclip.mp4".into());

    let file_len = tokio::fs::metadata(file_path)
        .await
        .with_context(|| format!("Failed to stat clip {}", file_path.display()))?
        .len();
    if file_len == 0 {
        return Err(anyhow!("Cannot upload empty clip {}", file_path.display()));
    }

    let file = tokio::fs::File::open(file_path)
        .await
        .with_context(|| format!("Failed to open clip {}", file_path.display()))?;

    let part = Part::stream_with_length(reqwest::Body::from(file), file_len)
        .file_name(file_name)
        .mime_str("video/mp4")?;

    let payload = serde_json::json!({
        "content": caption,
        "username": "LumaClip",
    });

    let form = Form::new()
        .text("payload_json", payload.to_string())
        .part("files[0]", part);

    let url = if webhook_url.contains('?') {
        format!("{webhook_url}&wait=true")
    } else {
        format!("{webhook_url}?wait=true")
    };

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .build()
        .context("Failed to build Discord HTTP client")?;
    let resp = client
        .post(&url)
        .multipart(form)
        .send()
        .await
        .context("Discord webhook HTTP request failed")?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!("Discord webhook rejected upload ({status}): {body}"));
    }

    let json: serde_json::Value = resp.json().await.unwrap_or_default();
    let message_id = json["id"].as_str().unwrap_or_default().to_string();
    let attachment_url = json["attachments"]
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|a| a["url"].as_str())
        .map(String::from);

    Ok(DiscordUploadResult {
        message_id,
        attachment_url,
    })
}
