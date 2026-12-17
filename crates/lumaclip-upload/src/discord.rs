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

const DISCORD_WEBHOOK_HOSTS: [&str; 4] = [
    "discord.com",
    "discordapp.com",
    "ptb.discord.com",
    "canary.discord.com",
];

/// Accepts only real Discord webhook URLs: `https://discord.com/api[/vN]/webhooks/<id>/<token>`.
/// Anything else (typo, `http://`, another host) is rejected up front instead of failing after
/// a full encode - and a clip is never posted to an arbitrary endpoint.
pub fn validate_discord_webhook_url(url: &str) -> Result<()> {
    const HINT: &str =
        "A Discord webhook URL looks like https://discord.com/api/webhooks/<id>/<token>";
    let parsed = reqwest::Url::parse(url.trim()).map_err(|_| anyhow!("Not a valid URL. {HINT}"))?;
    if parsed.scheme() != "https" {
        return Err(anyhow!("Webhook URL must start with https://. {HINT}"));
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if !DISCORD_WEBHOOK_HOSTS.contains(&host.as_str()) {
        return Err(anyhow!("That is not a Discord address. {HINT}"));
    }
    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|it| it.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    let is_version = |v: &str| {
        v.len() > 1 && v.starts_with('v') && v[1..].chars().all(|c| c.is_ascii_digit())
    };
    let rest: &[&str] = match segments.as_slice() {
        ["api", v, rest @ ..] if is_version(v) => rest,
        ["api", rest @ ..] => rest,
        _ => return Err(anyhow!("That is not a webhook address. {HINT}")),
    };
    match rest {
        ["webhooks", id, token]
            if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) && !token.is_empty() =>
        {
            Ok(())
        }
        _ => Err(anyhow!("That is not a webhook address. {HINT}")),
    }
}

/// Uploads a size-fitted `.mp4` clip directly to a user-configured Discord Webhook URL
/// using streaming file I/O (zero full-file RAM buffer).
pub async fn upload_to_discord_webhook(
    webhook_url: &str,
    file_path: &Path,
    caption: &str,
) -> Result<DiscordUploadResult> {
    validate_discord_webhook_url(webhook_url)?;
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
        // At least 5 minutes, and enough for large clips on a slow uplink (~2 Mbit/s).
        .timeout(Duration::from_secs((file_len / 250_000).clamp(300, 3_600)))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("Failed to build Discord HTTP client")?;
    let resp = client
        .post(&url)
        .multipart(form)
        .send()
        .await
        .map_err(webhook_request_error)?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if status.as_u16() == 413 || body.contains("40005") {
            return Err(anyhow!(
                "This clip ({:.1} MB) is larger than this Discord server accepts from a webhook. The limit depends on the server's boost level, not on your Nitro - pick a smaller Size-Fitter target and try again.",
                file_len as f64 / 1_000_000.0
            ));
        }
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

/// Turns a failed webhook request into an error that never contains the request URL: the
/// webhook URL *is* the secret (id + token) and these messages end up on screen and in logs.
fn webhook_request_error(e: reqwest::Error) -> anyhow::Error {
    anyhow::Error::new(e.without_url()).context("Discord webhook HTTP request failed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_discord_webhook_urls_are_accepted() {
        for ok in [
            "https://discord.com/api/webhooks/123456789012345678/abc-DEF_123",
            "https://discordapp.com/api/webhooks/1/t",
            "https://canary.discord.com/api/v10/webhooks/42/tok?thread_id=7",
            "  https://ptb.discord.com/api/webhooks/42/tok  ",
        ] {
            assert!(validate_discord_webhook_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "not a url",
            "http://discord.com/api/webhooks/1/t",
            "https://evil.example/api/webhooks/1/t",
            "https://discord.com.evil.example/api/webhooks/1/t",
            "https://discord.com/api/webhooks/1",
            "https://discord.com/api/webhooks/abc/t",
            "https://discord.com/channels/1/2",
            "https://127.0.0.1/api/webhooks/1/t",
        ] {
            assert!(validate_discord_webhook_url(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn upload_errors_never_contain_the_webhook_url() {
        let dir = std::env::temp_dir().join(format!("lumaclip_wh_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("clip.mp4");
        std::fs::write(&clip, b"not really a video").unwrap();

        // Rejected before any network I/O.
        let err = upload_to_discord_webhook("https://example.invalid/hook/SECRET", &clip, "")
            .await
            .unwrap_err();
        assert!(!format!("{err:#}").contains("SECRET"));
        let _ = std::fs::remove_dir_all(&dir);

        // A request that fails on the wire (nothing listens on this local port): reqwest
        // puts the full URL in its error text unless it is stripped.
        let url = "http://127.0.0.1:9/api/webhooks/123456/SECRET-TOKEN";
        let raw = reqwest::Client::new().post(url).send().await.unwrap_err();
        assert!(
            format!("{raw:#}").contains("SECRET-TOKEN"),
            "precondition: the raw error names the URL"
        );
        let raw = reqwest::Client::new().post(url).send().await.unwrap_err();
        let shown = format!("{:#}", webhook_request_error(raw));
        assert!(!shown.contains("SECRET-TOKEN") && !shown.contains("123456"), "{shown}");
    }
}
